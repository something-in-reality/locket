//! What the primary does: it begins once no follower holds an event its store lacks, appends
//! every batch, serves every subscription and read, and serves its events and bodies to its
//! followers.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Weak};
use std::time::Duration;

use schema::database::{Hash, Item, Offset, Put, Record, Start};
use schema::{Name, Placement, Principal, Site, TopicName, native};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::admit;
use crate::bodies::{Bodies, Staged};
use crate::client::{Contents, Items};
use crate::error::{Error, Result, Unanswered};
use crate::member::Member;
use crate::peer::{self, Peers as _, function};
use crate::store::{Appended, View};

/// The longest the primary waits for a follower to answer which offset it holds.
const ANSWER: Duration = Duration::from_secs(5);

/// Returns the principal the database's own events are authored by: `database` on `host`.
pub(crate) fn author(host: &Name) -> Principal {
    Principal::Component(Placement {
        component: native::DATABASE,
        site: Site::Host(host.clone()),
    })
}

impl Member {
    /// Returns once the primary may begin: at once if its store holds an event, and otherwise once
    /// every follower answers that it holds none.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Behind`] if a follower holds an event, and [`Error::Unavailable`] if a
    /// follower does not answer.
    pub(crate) async fn begin(&self) -> Result<()> {
        if self.store.offset() > Offset::ZERO {
            return Ok(());
        }
        let declaration = self.declaration()?;
        for follower in &declaration.replicas {
            let message = peer::message(&(), Vec::new());
            let response = self.kernel.request(follower, function::OFFSET, message);
            let response = tokio::time::timeout(ANSWER, response).await;
            let response = response.unwrap_or_else(|elapsed| {
                Err(schema::Error::Retry(format!("no answer: {elapsed}")))
            });
            let (offset, _) = peer::answer::<Offset>(response, None)?;
            if offset > Offset::ZERO {
                return Err(Error::Behind {
                    follower: follower.clone(),
                    offset,
                    primary: Offset::ZERO,
                });
            }
        }
        Ok(())
    }

    /// Appends `batch` by `author`: stores its bodies, notifying `stored` as their parts are
    /// stored ([`Bodies::stage`]), holds them, and appends its events.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`admit::append`], and the bodies' and the store's own.
    pub(crate) async fn append(
        &self,
        author: Principal,
        batch: Vec<Put<Contents>>,
        stored: &watch::Sender<()>,
    ) -> Result<Appended> {
        let declaration = self.declaration()?;
        let place = self.bodies.place(&declaration, &self.kernel)?;
        admit::append(&declaration, &author, &batch)?;
        let mut staged: Vec<Staged> = Vec::new();
        let mut puts = Vec::with_capacity(batch.len());
        for put in batch {
            let mut contents = None;
            let put = put.map_body(|body| contents = Some(body));
            let body = match contents {
                Some(contents) => {
                    let written = self.bodies.stage(&place, contents, stored).await?;
                    let body = written.body;
                    staged.push(written);
                    Some(body)
                }
                None => None,
            };
            puts.push(put.map_body(|()| body.expect("a put with a body was staged")));
        }
        if !staged.is_empty() {
            let hashes: Vec<Hash> = staged.iter().map(|staged| staged.body.hash).collect();
            let moving = self.bodies.lock().await;
            crate::blocking(|| self.store.hold(self.now(), &hashes))?;
            for staged in &staged {
                Bodies::promote(&place, staged, &moving).await?;
            }
        }
        crate::blocking(|| (self.store).append(&author, self.now(), &puts, &declaration.topics))
    }

    /// Subscribes `author` to `topic`, or its key `key`, from `start`.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`admit::subscribe`].
    pub(crate) fn subscribe(
        self: &Arc<Self>,
        author: Principal,
        topic: TopicName,
        key: Option<String>,
        start: Start,
    ) -> Result<Items> {
        let declaration = self.declaration()?;
        admit::subscribe(&declaration, &author, &topic, key.as_deref())?;
        let (sender, receiver) = Items::channel();
        let subscription = Subscription {
            member: Arc::downgrade(self),
            author,
            topic,
            key,
            start,
        };
        let task = tokio::spawn(async move {
            if let Err(error) = subscription.serve(&sender).await {
                drop(sender.send(Err(error)).await);
            }
        });
        Ok(Items::new(receiver, task))
    }

    /// Returns the body `hash` to `author`, verified as it is read.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`admit::read`], and [`Error::Unnamed`] where the store does not
    /// hold the body.
    pub(crate) async fn read(&self, author: Principal, hash: Hash) -> Result<Contents> {
        let declaration = self.declaration()?;
        let naming = crate::blocking(|| self.store.naming(&hash))?;
        admit::read(&declaration, &author, &hash, &naming)?;
        self.give(hash).await
    }

    /// Returns the body `hash`, for a follower.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unnamed`] where the store does not hold it.
    pub(crate) async fn give(&self, hash: Hash) -> Result<Contents> {
        if !crate::blocking(|| self.store.holds(&hash))? {
            return Err(Error::Unnamed(hash));
        }
        Bodies::read(&self.place()?, hash).await
    }

    /// Returns the events after `after`, for a follower whose event at `after` is `at`: each page
    /// of the events the store holds, then each batch appended, each followed by a bookmark at
    /// the offset it reaches. Each range is read through one view of the store, so compaction
    /// while it is read removes none of its events. A store that holds fewer events yields only
    /// its first bookmark, and one that holds another event at `after` yields
    /// [`Error::Diverged`] ([`diverged`]).
    pub(crate) fn follow(self: &Arc<Self>, after: Offset, at: Option<Record>) -> Items {
        let (sender, receiver) = Items::channel();
        let (member, stored, stopped) = (
            Arc::downgrade(self),
            self.store.stored(),
            self.stopped.clone(),
        );
        let task = tokio::spawn(async move {
            if let Err(error) = followed(&member, after, at, stored, &stopped, &sender).await {
                drop(sender.send(Err(error)).await);
            }
        });
        Items::new(receiver, task)
    }
}

/// Sends a follower the events after `after` on `sender`, as [`Member::follow`] describes, until
/// it drops them or the member stops.
///
/// # Errors
///
/// Returns [`Error::Unavailable`] once the member stops, and the store's failure.
async fn followed(
    member: &Weak<Member>,
    after: Offset,
    at: Option<Record>,
    mut stored: watch::Receiver<Offset>,
    stopped: &CancellationToken,
    sender: &mpsc::Sender<Result<Item>>,
) -> Result<()> {
    let mut last = after;
    stored.mark_unchanged();
    let mut view = viewed(member)?;
    let own = crate::blocking(|| view.at(after))?;
    if diverged(at.as_ref(), own.as_ref()) {
        return Err(Error::Diverged { offset: after });
    }
    let mut upto = crate::blocking(|| view.offset())?;
    if upto <= last && sender.send(Ok(Item::Bookmark(upto))).await.is_err() {
        return Ok(());
    }
    loop {
        while last < upto {
            let (records, reached) = crate::blocking(|| view.log(last, upto))?;
            for record in records {
                if sender.send(Ok(Item::Event(record))).await.is_err() {
                    return Ok(());
                }
            }
            if sender.send(Ok(Item::Bookmark(reached))).await.is_err() {
                return Ok(());
            }
            last = reached;
        }
        drop(view);
        tokio::select! {
            () = stopped.cancelled() => return Err(Error::unavailable(Unanswered::Stopped)),
            changed = stored.changed() => if changed.is_err() {
                return Err(Error::unavailable(Unanswered::Stopped));
            },
        }
        view = viewed(member)?;
        upto = crate::blocking(|| view.offset())?;
    }
}

/// Returns a view of the store of `member`, which later writes do not change.
///
/// # Errors
///
/// Returns [`Error::Unavailable`] once the member is dropped.
fn viewed(member: &Weak<Member>) -> Result<View> {
    let member = member.upgrade();
    let member = member.ok_or_else(|| Error::unavailable(Unanswered::Stopped))?;
    Ok(member.store.view())
}

/// Returns whether a follower whose event at the offset it follows from is `at` holds another
/// history than the primary, whose event there is `own`: both hold an event there, and the two
/// differ. Where either has none, as after retention removed it, nothing is compared.
fn diverged(at: Option<&Record>, own: Option<&Record>) -> bool {
    matches!((at, own), (Some(at), Some(own)) if at != own)
}

/// A subscription the primary serves.
struct Subscription {
    member: Weak<Member>,
    author: Principal,
    topic: TopicName,
    key: Option<String>,
    start: Start,
}

impl Subscription {
    /// Returns the member serving the subscription.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] once the member is dropped.
    fn member(&self) -> Result<Arc<Member>> {
        (self.member.upgrade()).ok_or_else(|| Error::unavailable(Unanswered::Stopped))
    }

    /// Sends the subscription's items on `sender`: the stored events its start names, a bookmark,
    /// then each batch and its bookmark, until the reader drops them or a declaration withdraws
    /// the author's grant.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Denied`] once a declaration withdraws the grant, and the store's failure.
    async fn serve(&self, sender: &mpsc::Sender<Result<Item>>) -> Result<()> {
        let (mut stored, mut declarations, stopped, view) = {
            let member = self.member()?;
            let stored = member.store.stored();
            let view = member.store.view();
            let declarations = member.declarations.clone();
            (stored, declarations, member.stopped.clone(), view)
        };
        let upto = crate::blocking(|| view.offset())?;
        let after = match self.start {
            Start::All => Offset::ZERO,
            Start::After(after) => after,
            Start::Newest => {
                let newest = crate::blocking(|| view.newest(&self.topic, self.key.as_deref()))?;
                for record in newest {
                    if sender.send(Ok(Item::Event(record))).await.is_err() {
                        return Ok(());
                    }
                }
                upto
            }
        };
        if self.send(sender, &view, after, upto).await?.is_none()
            || sender.send(Ok(Item::Bookmark(upto))).await.is_err()
        {
            return Ok(());
        }
        drop(view);
        let mut last = upto;
        loop {
            tokio::select! {
                () = stopped.cancelled() => return Err(Error::unavailable(Unanswered::Stopped)),
                changed = stored.changed() => if changed.is_err() {
                    return Err(Error::unavailable(Unanswered::Stopped));
                },
                changed = declarations.changed() => {
                    if changed.is_err() {
                        return Err(Error::unavailable(Unanswered::Stopped));
                    }
                    let declaration = declarations.borrow_and_update().clone();
                    if let Some(declaration) = declaration {
                        admit::subscribe(&declaration, &self.author, &self.topic, self.key.as_deref())?;
                    }
                    continue;
                }
            }
            let view = viewed(&self.member)?;
            let now = crate::blocking(|| view.offset())?;
            if now <= last {
                continue;
            }
            let Some(found) = self.send(sender, &view, last, now).await? else {
                return Ok(());
            };
            drop(view);
            if found && sender.send(Ok(Item::Bookmark(now))).await.is_err() {
                return Ok(());
            }
            last = now;
        }
    }

    /// Sends on `sender` the subscription's events in `view` after `after` and at or before
    /// `upto`, as each page is read; from a subscription that starts from the newest events, less
    /// each event its page replaces. Every page is read through the one view, so compaction while
    /// they are sent removes none of the range's events. Returns whether the topic has any event
    /// in that range, of the subscription's key or another, after which the subscription yields a
    /// bookmark; or `None` once the reader drops the items.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn send(
        &self,
        sender: &mpsc::Sender<Result<Item>>,
        view: &View,
        after: Offset,
        upto: Offset,
    ) -> Result<Option<bool>> {
        let (mut from, mut found) = (after, false);
        while from < upto {
            let (records, reached, any) =
                crate::blocking(|| view.events(&self.topic, self.key.as_deref(), from, upto))?;
            found |= any;
            let records = match self.start {
                Start::All | Start::After(_) => records,
                Start::Newest => newest(records),
            };
            for record in records {
                if sender.send(Ok(Item::Event(record))).await.is_err() {
                    return Ok(None);
                }
            }
            from = reached;
        }
        Ok(Some(found))
    }
}

/// Returns `records` less each one a later record of its key replaces.
fn newest(records: Vec<Record>) -> Vec<Record> {
    let mut last: BTreeMap<Option<&str>, Offset> = BTreeMap::new();
    for record in &records {
        last.insert(record.key.as_deref(), record.offset);
    }
    let kept: BTreeSet<Offset> = last.into_values().collect();
    records
        .into_iter()
        .filter(|record| kept.contains(&record.offset))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_from_the_newest_events_omits_what_it_replaces() {
        let record = |offset: u64, key: &str| Record {
            topic: TopicName::from_static("test.notes.v1"),
            offset: Offset::from(offset),
            key: Some(key.to_owned()),
            value: Some(vec![]),
            body: None,
            author: Principal::Operator,
            time: 0,
        };
        let page = vec![record(1, "a"), record(2, "c"), record(3, "a")];
        let kept: Vec<u64> = newest(page)
            .iter()
            .map(|record| u64::from(record.offset))
            .collect();
        assert_eq!(kept, [2, 3]);
    }

    #[test]
    fn a_follower_diverges_where_both_hold_an_event_at_its_offset_and_the_two_differ() {
        let event = |value: &[u8]| Record {
            topic: TopicName::from_static("test.notes.v1"),
            offset: Offset::from(7),
            key: None,
            value: Some(value.to_vec()),
            body: None,
            author: Principal::Operator,
            time: 1,
        };
        let (own, other) = (event(b"own"), event(b"other"));
        assert!(diverged(Some(&other), Some(&own)));
        assert!(!diverged(Some(&own), Some(&own)));
        assert!(!diverged(None, Some(&own)));
        assert!(!diverged(Some(&own), None));
    }
}
