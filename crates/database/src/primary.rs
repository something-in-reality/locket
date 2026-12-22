//! What the primary does: it begins once no follower holds an event its store lacks, appends
//! every batch, serves every subscription and read, and serves its events and bodies to its
//! followers.

use std::sync::{Arc, Weak};
use std::time::Duration;

use schema::database::{Hash, Item, Offset, Put, Start};
use schema::{Name, Placement, Principal, Site, TopicName, native};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::admit;
use crate::bodies::{Bodies, Staged};
use crate::client::{Contents, Items};
use crate::error::{Error, Refused, Result, Unanswered};
use crate::member::Member;
use crate::peer::{self, Follow, Followed, Peers as _, function};
use crate::store::{Appended, Epoch, View};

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
    /// Returns [`Refused::Behind`] if a follower holds an event, and [`Error::Unavailable`] if a
    /// follower does not answer.
    pub(crate) async fn begin(&self) -> Result<()> {
        if self.store.offset() > Offset::ZERO {
            return Ok(());
        }
        for (follower, offset) in self.followers().await? {
            if offset > Offset::ZERO {
                return Err(Refused::Behind {
                    follower,
                    offset,
                    primary: Offset::ZERO,
                }
                .into());
            }
        }
        Ok(())
    }

    /// Returns each follower with the offset of its last event, once every follower answers. A
    /// follower answers only the host that the declaration it applies makes the primary, so where
    /// all do, none of them is the primary of a newer declaration.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] if a follower does not answer, or refuses because it applies
    /// a declaration of another primary.
    pub(crate) async fn followers(&self) -> Result<Vec<(Name, Offset)>> {
        let declaration = self.declaration()?;
        let mut followers = Vec::new();
        for follower in &declaration.replicas {
            let message = peer::message(&(), Vec::new());
            let response = self.kernel.request(follower, function::OFFSET, message);
            let response = tokio::time::timeout(ANSWER, response).await;
            let response = response.unwrap_or_else(|elapsed| {
                Err(schema::Error::Retry(format!("no answer: {elapsed}")))
            });
            let (offset, _) = peer::answer::<Offset>(response, None)?;
            followers.push((follower.clone(), offset));
        }
        Ok(followers)
    }

    /// Appends `batch` to `topic` by `author`: stores its bodies, notifying `stored` as their parts
    /// are stored ([`Bodies::stage`]), holds them, and appends its events. Only a batch with a body
    /// reaches the place the declaration keeps bodies in.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`admit::append`], and the bodies' and the store's own.
    pub(crate) async fn append(
        &self,
        author: Principal,
        topic: &TopicName,
        batch: Vec<Put<Contents>>,
        stored: &watch::Sender<()>,
    ) -> Result<Appended> {
        let declaration = self.declaration()?;
        admit::append(&declaration, &author, topic, &batch)?;
        let bodied = batch.iter().any(|put| put.body.is_some());
        let place = (bodied.then(|| self.bodies.place(&declaration, &self.kernel))).transpose()?;
        let mut staged: Vec<Staged> = Vec::new();
        let mut puts = Vec::with_capacity(batch.len());
        for put in batch {
            let mut contents = None;
            let put = put.map_body(|body| contents = Some(body));
            let body = match contents {
                Some(contents) => {
                    let place = place.as_ref().expect("a batch with a body has its place");
                    let written = self.bodies.stage(place, contents, stored).await?;
                    let body = written.body;
                    staged.push(written);
                    Some(body)
                }
                None => None,
            };
            puts.push(put.map_body(|()| body.expect("a put with a body was staged")));
        }
        if let Some(place) = &place {
            let hashes: Vec<Hash> = staged.iter().map(|staged| staged.body.hash).collect();
            let moving = self.bodies.lock().await;
            self.write(|store| store.hold(self.now(), &hashes))?;
            for staged in &staged {
                Bodies::promote(place, staged, &moving).await?;
            }
        }
        let topics = &declaration.topics;
        self.write(|store| store.append(self.epoch, &author, self.now(), topic, &puts, topics))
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

    /// Returns the body `hash`, which an event of `topic` names, to `author`, verified as it is
    /// read.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`admit::read`], and [`Refused::Unnamed`] where the store does not
    /// hold the body.
    pub(crate) async fn read(
        &self,
        author: Principal,
        topic: &TopicName,
        hash: Hash,
    ) -> Result<Contents> {
        let declaration = self.declaration()?;
        let naming = crate::blocking(|| self.store.naming(&hash))?;
        admit::read(&declaration, &author, topic, &hash, &naming)?;
        self.give(hash).await
    }

    /// Returns the body `hash`, for a follower.
    ///
    /// # Errors
    ///
    /// Returns [`Refused::Unnamed`] where the store does not hold it.
    pub(crate) async fn give(&self, hash: Hash) -> Result<Contents> {
        if !crate::blocking(|| self.store.holds(&hash))? {
            return Err(Refused::Unnamed(hash).into());
        }
        Bodies::read(&self.place()?, hash).await
    }

    /// Returns the events after the offset `follow` names, for `follower`: each page of the
    /// events the store holds, then each batch appended, each followed by a bookmark at the
    /// offset it reaches with the epochs that begin in it. Each range is read through one view of
    /// the store, so compaction while it is read removes none of its events. It yields
    /// [`Refused::Behind`] or [`Refused::Diverged`] first where the follower does not hold a prefix
    /// of the store's history ([`judge`]), and otherwise a bookmark at once if it holds every
    /// event.
    pub(crate) fn follow(self: &Arc<Self>, follower: Name, follow: Follow) -> Items<Followed> {
        let (sender, receiver) = Items::channel();
        let (member, stored, stopped) = (
            Arc::downgrade(self),
            self.store.stored(),
            self.stopped.clone(),
        );
        let task = tokio::spawn(async move {
            let followed = followed(&member, &follower, follow, stored, &stopped, &sender);
            if let Err(error) = followed.await {
                drop(sender.send(Err(error)).await);
            }
        });
        Items::new(receiver, task)
    }
}

/// Sends `follower` the events after the offset `follow` names on `sender`, as
/// [`Member::follow`] describes, until it drops them or the member stops.
///
/// # Errors
///
/// Returns the errors of [`judge`], [`Error::Unavailable`] once the member stops, and the
/// store's failure.
async fn followed(
    member: &Weak<Member>,
    follower: &Name,
    follow: Follow,
    mut stored: watch::Receiver<Offset>,
    stopped: &CancellationToken,
    sender: &mpsc::Sender<Result<Followed>>,
) -> Result<()> {
    let mut last = follow.after;
    stored.mark_unchanged();
    let mut view = viewed(member)?;
    let mut upto = crate::blocking(|| view.offset())?;
    let own = crate::blocking(|| view.epoch(follow.after))?;
    judge(follower, &follow, upto, own)?;
    let caught = Followed::Bookmark {
        upto,
        epochs: Vec::new(),
    };
    if upto == last && sender.send(Ok(caught)).await.is_err() {
        return Ok(());
    }
    loop {
        while last < upto {
            let (records, reached) = crate::blocking(|| view.log(last, upto))?;
            let epochs = crate::blocking(|| view.epochs(last, reached))?;
            for record in records {
                if sender.send(Ok(Followed::Event(record))).await.is_err() {
                    return Ok(());
                }
            }
            let bookmark = Followed::Bookmark {
                upto: reached,
                epochs,
            };
            if sender.send(Ok(bookmark)).await.is_err() {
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

/// Judges whether `follower`, which `follow` names its last offset and that offset's epoch,
/// holds a prefix of the primary's history, where the primary's last offset is `upto` and `own`
/// is the primary's epoch at the follower's offset. The same offset under the same epoch is the
/// same history up to it, since one primary appends under each epoch, so no event needs to be
/// compared, and compaction removes nothing this reads.
///
/// # Errors
///
/// Returns [`Refused::Behind`] where the follower's last offset is after `upto`, and
/// [`Refused::Diverged`] where its epoch there is not `own`.
fn judge(follower: &Name, follow: &Follow, upto: Offset, own: Option<Epoch>) -> Result<()> {
    if follow.after > upto {
        return Err(Refused::Behind {
            follower: follower.clone(),
            offset: follow.after,
            primary: upto,
        }
        .into());
    }
    if follow.epoch != own {
        return Err(Refused::Diverged {
            offset: follow.after,
        }
        .into());
    }
    Ok(())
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
    /// the author's connection.
    ///
    /// # Errors
    ///
    /// Returns [`Refused::Denied`] once a declaration withdraws the connection, and the store's
    /// failure.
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
    /// `upto`, as each page is read. Every page is read through the one view, so compaction while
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

#[cfg(test)]
mod tests {
    use super::*;

    use std::assert_matches;

    use schema::test::GUEST;

    #[test]
    fn a_follower_follows_only_from_an_offset_of_the_primarys_epoch_there() {
        let follow = |after: u64, epoch: Option<u64>| Follow {
            after: Offset::from(after),
            epoch: epoch.map(Epoch),
        };
        let judged = |follow: Follow, upto: u64, own: Option<u64>| {
            judge(&GUEST, &follow, Offset::from(upto), own.map(Epoch))
        };
        assert_matches!(judged(follow(0, None), 9, None), Ok(()));
        assert_matches!(judged(follow(7, Some(2)), 9, Some(2)), Ok(()));
        assert_matches!(judged(follow(9, Some(2)), 9, Some(2)), Ok(()));
        assert_matches!(
            judged(follow(7, Some(2)), 9, Some(3)),
            Err(Error::Refused(Refused::Diverged { offset })) if offset == Offset::from(7)
        );
        assert_matches!(
            judged(follow(7, Some(2)), 9, None),
            Err(Error::Refused(Refused::Diverged { .. }))
        );
        assert_matches!(
            judged(follow(10, Some(2)), 9, Some(2)),
            Err(Error::Refused(Refused::Behind { follower, offset, primary }))
                if follower == GUEST && offset == Offset::from(10) && primary == Offset::from(9)
        );
    }
}
