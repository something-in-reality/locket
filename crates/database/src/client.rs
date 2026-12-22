//! [`Client`]: the database as one principal accesses it. On the primary's host it is served by
//! the primary, once it has started; on any other host each operation is forwarded to the
//! primary. A subscription is resumed when the primary is lost: where it began until it yields an
//! item, and then after the last item it yielded, unless the primary's history then ends before
//! that item, which ends the subscription.

use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBuilder, Retryable as _};
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{Stream, StreamExt as _};
use schema::Request as _;
use schema::database::{Append, Conflict, Hash, Item, Offset, Put, Read, Start, Subscribe};
use schema::{Name, Principal, TopicName, Transient};
use tokio::sync::{mpsc, watch};
use tokio_util::task::AbortOnDropHandle;

use crate::Shared;
use crate::error::{Error, Result, Unanswered};
use crate::member::{Member, Role};
use crate::peer::{self, Appending, Delivery, Forwarded, Peers as _};
use crate::store::Appended;

/// A body's bytes, as a [`Client`] writes and reads them: chunks, ending with the writer's or the
/// reader's error where they are incomplete.
pub type Contents = BoxStream<'static, schema::Result<Bytes>>;

/// The longest an append or a read waits for the primary, and an append for the next chunk of its
/// bodies read or part of them stored.
const FORWARDED: Duration = Duration::from_secs(60);

/// The waits between attempts to reach the primary: from a quarter of a second, doubling to ten
/// seconds, without end. An operation is attempted again after each while the primary does not
/// answer; a subscription that loses it resumes after each, starting over once it yields an item;
/// and a follower follows it again after each.
pub(crate) const WAITS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_millis(250))
    .with_max_delay(Duration::from_secs(10))
    .without_max_times();

/// The number of items a subscription buffers ahead of its reader.
const BUFFERED: usize = 64;

/// The database as one principal accesses it: every append is authored by the principal, and
/// every read admitted by its connections.
#[derive(Clone)]
pub struct Client {
    shared: Arc<Shared>,
    author: Principal,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("author", &self.author)
            .finish_non_exhaustive()
    }
}

/// The items of a subscription, read ahead by a task that ends when they are dropped; or of a
/// follower's stream of the primary's log.
pub struct Items<T = Item> {
    items: mpsc::Receiver<Result<T>>,
    _task: AbortOnDropHandle<()>,
}

impl<T> fmt::Debug for Items<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Items").finish_non_exhaustive()
    }
}

impl<T> Items<T> {
    /// Returns the items `task` sends on the channel whose receiver is `items`.
    pub(crate) fn new(items: mpsc::Receiver<Result<T>>, task: tokio::task::JoinHandle<()>) -> Self {
        Items {
            items,
            _task: AbortOnDropHandle::new(task),
        }
    }

    /// Returns a channel for the items.
    pub(crate) fn channel() -> (mpsc::Sender<Result<T>>, mpsc::Receiver<Result<T>>) {
        mpsc::channel(BUFFERED)
    }
}

impl<T> Stream for Items<T> {
    type Item = Result<T>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<T>>> {
        self.items.poll_recv(cx)
    }
}

impl Client {
    /// Returns the database of `shared` as `author` accesses it.
    pub(crate) fn new(shared: Arc<Shared>, author: Principal) -> Client {
        Client { shared, author }
    }

    /// Returns the serial of the declaration the instance applies.
    fn serial(&self) -> Option<u64> {
        self.shared
            .declaration()
            .map(|declaration| declaration.serial)
    }
}

impl schema::database::Database for Client {
    type Error = Error;
    type Items = Items;
    type Contents = Contents;

    async fn append(
        &self,
        topic: &TopicName,
        batch: Vec<Put<Contents>>,
    ) -> Result<std::result::Result<Offset, Conflict>> {
        let (shared, author, serial, topic) = (
            Arc::clone(&self.shared),
            self.author.clone(),
            self.serial(),
            topic.clone(),
        );
        let (progress, progressed) = watch::channel(());
        let batch = (batch.into_iter())
            .map(|put| put.map_body(|contents| flowing(contents, progress.clone())))
            .collect();
        let appended: BoxFuture<'static, _> = Box::pin(async move {
            let appended = async {
                match local(&shared).await {
                    Some(member) => member.append(author, &topic, batch, &progress).await,
                    None => {
                        forward_append(&shared, &author, &topic, batch, serial, &progress).await
                    }
                }
            };
            tokio::select! {
                appended = appended => appended,
                () = stalled(progressed) => {
                    Err(Error::unavailable(Unanswered::Stalled(FORWARDED)))
                }
            }
        });
        appended.await
    }

    async fn subscribe(&self, topic: &TopicName, key: Option<&str>, start: Start) -> Result<Items> {
        let request = Forwarded {
            author: self.author.clone(),
            request: Subscribe {
                topic: topic.to_string(),
                key: key.map(str::to_owned),
                start,
            },
        };
        let subscribed: BoxFuture<'static, _> =
            Box::pin(subscribe(Arc::clone(&self.shared), topic.clone(), request));
        subscribed.await
    }

    async fn read(&self, topic: &TopicName, hash: &Hash) -> Result<Contents> {
        let (shared, author, serial, topic, hash) = (
            Arc::clone(&self.shared),
            self.author.clone(),
            self.serial(),
            topic.clone(),
            *hash,
        );
        let read: BoxFuture<'static, _> = Box::pin(async move {
            let read = async {
                match local(&shared).await {
                    Some(member) => member.read(author, &topic, hash).await,
                    None => forward_read(&shared, &author, &topic, hash, serial).await,
                }
            };
            tokio::time::timeout(FORWARDED, read)
                .await
                .unwrap_or_else(|elapsed| Err(Error::unavailable(elapsed)))
        });
        read.await
    }

    fn undecodable(topic: &TopicName, bookmark: Offset, error: &postcard::Error) {
        tracing::warn!("an event of `{topic}` at or before {bookmark} is not its type: {error}");
    }

    fn is_transient(error: &Error) -> bool {
        Transient::is_transient(error)
    }
}

/// Returns `contents`, which notify `progress` as each chunk is read.
fn flowing(contents: Contents, progress: watch::Sender<()>) -> Contents {
    contents.inspect(move |_| progress.send_replace(())).boxed()
}

/// Returns once [`FORWARDED`] passes with no progress of an append notified on `progressed`: no
/// chunk of a body read, and no part of one stored. That is an append's deadline, which bounds
/// reaching the primary and its answer but not a body's transfer, however long, while its bytes
/// keep reaching the primary and its parts the place it stores them.
async fn stalled(mut progressed: watch::Receiver<()>) {
    while let Ok(Ok(())) = tokio::time::timeout(FORWARDED, progressed.changed()).await {}
}

/// Returns the primary of this host, waiting for it while the declaration makes the host the
/// primary and it has not started; or `None` where the host is not the primary, so the operation
/// is forwarded, as it is once a declaration makes another host the primary while this one waits.
async fn local(shared: &Shared) -> Option<Arc<Member>> {
    let mut members = shared.member.subscribe();
    let mut declarations = shared.declarations();
    loop {
        let member = members.borrow_and_update().clone();
        if let Some(member) = member.filter(|member| member.role == Role::Primary) {
            return Some(member);
        }
        let declaration = declarations.borrow_and_update().clone()?;
        if Role::of(&declaration, shared.host.as_ref()) != Some(Role::Primary) {
            return None;
        }
        let changed = tokio::select! {
            changed = members.changed() => changed,
            changed = declarations.changed() => changed,
        };
        if changed.is_err() {
            return None;
        }
    }
}

/// Returns the host of the primary to forward to.
///
/// # Errors
///
/// Returns [`Error::Unavailable`] before the instance applies a declaration.
fn primary(shared: &Shared) -> Result<Name> {
    let declaration = shared
        .declaration()
        .ok_or_else(|| Error::unavailable(Unanswered::Undeclared))?;
    Ok(declaration.database.clone())
}

/// Forwards the append of `batch` to `topic` by `author` to the primary, notifying `stored` as it
/// reports each part of the bodies stored, and returns its answer, as the instance holding the
/// declaration of `serial` returns it. A failure to reach the primary is not tried again: the batch
/// may have been appended.
async fn forward_append(
    shared: &Shared,
    author: &Principal,
    topic: &TopicName,
    batch: Vec<Put<Contents>>,
    serial: Option<u64>,
    stored: &watch::Sender<()>,
) -> Result<Appended> {
    let declaration = shared
        .declaration()
        .ok_or_else(|| Error::unavailable(Unanswered::Undeclared))?;
    crate::admit::append(&declaration, author, topic, &batch)?;
    let primary = declaration.database.clone();
    let mut streams = Vec::new();
    let puts = batch
        .into_iter()
        .map(|put| {
            put.map_body(|contents| {
                streams.push(contents);
            })
        })
        .collect();
    let append = Forwarded {
        author: author.clone(),
        request: Append {
            topic: topic.to_string(),
            puts,
        },
    };
    let response = shared
        .kernel
        .request(&primary, Append::FUNCTION, peer::message(&append, streams))
        .await;
    let ((), mut streams) = peer::answer::<()>(response, serial)?;
    let frames = streams
        .pop()
        .ok_or_else(|| Error::unavailable(Unanswered::Streamless))?;
    let mut frames = net::unframed::<Appending>(frames);
    while let Some(frame) = frames.next().await {
        match frame.map_err(Error::unavailable)? {
            Appending::Stored => {
                stored.send_replace(());
            }
            Appending::Answer(answer) => return answer.map_err(|refusal| refusal.error(serial)),
        }
    }
    Err(Error::unavailable(Unanswered::Unfinished))
}

/// Forwards the read of the body `hash` of `topic` by `author` to the primary, again after each of
/// [`WAITS`] until it answers, and returns the body, verified again as it is read here.
async fn forward_read(
    shared: &Shared,
    author: &Principal,
    topic: &TopicName,
    hash: Hash,
    serial: Option<u64>,
) -> Result<Contents> {
    let read = move || async move {
        let primary = primary(shared)?;
        let read = Forwarded {
            author: author.clone(),
            request: Read {
                topic: topic.to_string(),
                hash,
            },
        };
        let response = shared
            .kernel
            .request(&primary, Read::FUNCTION, peer::message(&read, Vec::new()))
            .await;
        let ((), mut streams) = peer::answer::<()>(response, serial)?;
        let contents = streams
            .pop()
            .ok_or_else(|| Error::unavailable(Unanswered::Streamless))?;
        Ok(crate::bodies::verified(contents, hash))
    };
    read.retry(WAITS)
        .sleep(tokio::time::sleep)
        .when(Error::is_unavailable)
        .notify(|error, _| tracing::debug!("failed to read body {hash}: {error}"))
        .await
}

/// The items of a subscription, as the primary serves them.
type Served = BoxStream<'static, Result<Item>>;

/// Subscribes as `request` asks, and returns the items once the primary admits the subscription.
/// When the primary is lost, the items resume after the last one yielded, once it admits them
/// again; as soon as the declaration names another primary, whose events may differ from those
/// yielded, they end with [`Error::Moved`], and once the primary bookmarks a history that ends
/// before the last item yielded, as one whose store was lost does, with [`Error::Rewound`].
async fn subscribe(
    shared: Arc<Shared>,
    topic: TopicName,
    request: Forwarded<Subscribe>,
) -> Result<Items> {
    let mut declarations = shared.declarations();
    let (primary, mut served) = serve(&shared, &topic, &request, None).await?;
    let (sender, receiver) = Items::channel();
    let task = tokio::spawn(async move {
        // The offset every yielded item is at or before, and the last bookmark yielded, if any:
        // the first bookmark is yielded even at offset zero, when the database holds no event.
        let (mut last, mut bookmarked) = (Offset::ZERO, None);
        let mut yielded = false;
        let mut waits = WAITS.build();
        let mut declared = true;
        loop {
            let next = tokio::select! {
                next = served.next() => next,
                changed = declarations.changed(), if declared => {
                    declared = changed.is_ok();
                    let declaration = declarations.borrow_and_update().clone();
                    let moved = declaration.map_or(Ok(()), |declaration| {
                        moved(Some(&primary), &declaration.database)
                    });
                    if let Err(moved) = moved {
                        drop(sender.send(Err(moved)).await);
                        return;
                    }
                    continue;
                }
            };
            let ended = match next {
                Some(Ok(item)) => {
                    let item = match item {
                        Item::Event(event) if event.offset > last => {
                            last = event.offset;
                            Item::Event(event)
                        }
                        Item::Bookmark(bookmark) if bookmark < last => {
                            let (primary, offset) = (primary.clone(), last);
                            drop(sender.send(Err(Error::Rewound { primary, offset })).await);
                            return;
                        }
                        Item::Bookmark(bookmark)
                            if bookmarked.is_none_or(|bookmarked| bookmark > bookmarked) =>
                        {
                            (last, bookmarked) = (bookmark, Some(bookmark));
                            Item::Bookmark(bookmark)
                        }
                        Item::Event(_) | Item::Bookmark(_) => continue,
                    };
                    (waits, yielded) = (WAITS.build(), true);
                    if sender.send(Ok(item)).await.is_err() {
                        return;
                    }
                    continue;
                }
                Some(Err(error)) if error.is_transient() => schema::Report::new(&error).to_string(),
                Some(Err(error)) => {
                    drop(sender.send(Err(error)).await);
                    return;
                }
                None => "the primary ended it".to_owned(),
            };
            tracing::debug!("subscription to `{topic}` lost: {ended}");
            tokio::time::sleep(waits.next().expect("the waits are without end")).await;
            let mut resumed = request.clone();
            resumed.request.start = resumed_at(request.request.start, last, yielded);
            match serve(&shared, &topic, &resumed, Some(&primary)).await {
                Ok((_, resumed)) => served = resumed,
                Err(error) => {
                    drop(sender.send(Err(error)).await);
                    return;
                }
            }
        }
    });
    Ok(Items::new(receiver, task))
}

/// Returns where a subscription that began at `start` resumes once the primary that served it is
/// lost, having yielded every item at or before `last` if `yielded`: where it began until it
/// yields an item, and then after the later of `last` and the offset it began after. One that
/// began from each key's newest value and has yielded some resumes after `last`, which folds to
/// the same table.
fn resumed_at(start: Start, last: Offset, yielded: bool) -> Start {
    match start {
        Start::After(after) => Start::After(after.max(last)),
        Start::All | Start::Newest if yielded => Start::After(last),
        Start::All | Start::Newest => start,
    }
}

/// Returns the items of `request`, a subscription to `topic`, from the primary, on this host or
/// another, attempted again after each of [`WAITS`] while it does not answer, and the host of the
/// primary that serves them.
///
/// # Errors
///
/// Returns [`Error::Moved`] where the primary is not `began`, the primary that served the
/// subscription before, and a refusal other than [`Error::Unavailable`].
async fn serve(
    shared: &Shared,
    topic: &TopicName,
    request: &Forwarded<Subscribe>,
    began: Option<&Name>,
) -> Result<(Name, Served)> {
    let served = move || async move {
        match local(shared).await {
            Some(member) => {
                moved(began, &member.host)?;
                let Subscribe { key, start, .. } = request.request.clone();
                let author = request.author.clone();
                let items = member.subscribe(author, topic.clone(), key, start)?;
                Ok((member.host.clone(), items.boxed()))
            }
            None => forwarded(shared, request, began).await,
        }
    };
    served
        .retry(WAITS)
        .sleep(tokio::time::sleep)
        .when(Error::is_unavailable)
        .notify(|error, _| tracing::debug!("failed to subscribe to `{topic}`: {error}"))
        .await
}

/// Sends `request` to the primary on another host, and returns its host and the items it serves.
///
/// # Errors
///
/// Returns [`Error::Moved`] where the primary is not `began`, the primary's refusal, and
/// [`Error::Unavailable`] where it does not answer.
async fn forwarded(
    shared: &Shared,
    request: &Forwarded<Subscribe>,
    began: Option<&Name>,
) -> Result<(Name, Served)> {
    let primary = primary(shared)?;
    moved(began, &primary)?;
    let message = peer::message(request, Vec::new());
    let response = shared
        .kernel
        .request(&primary, Subscribe::FUNCTION, message)
        .await;
    let serial = shared.declaration().map(|declaration| declaration.serial);
    let ((), mut streams) = peer::answer::<()>(response, serial)?;
    let items = streams
        .pop()
        .ok_or_else(|| Error::unavailable(Unanswered::Streamless))?;
    let deliveries = net::unframed::<Delivery>(items);
    let items = deliveries.map(move |delivery| match delivery {
        Ok(Delivery::Item(item)) => Ok(item),
        Ok(Delivery::End(refusal)) => Err(refusal.error(serial)),
        Err(error) => Err(Error::unavailable(error)),
    });
    Ok((primary, items.boxed()))
}

/// Returns whether a subscription that `began` served may be served by `primary`: by the primary
/// that served it before, if any.
///
/// # Errors
///
/// Returns [`Error::Moved`] for another primary.
fn moved(began: Option<&Name>, primary: &Name) -> Result<()> {
    match began {
        Some(began) if began != primary => Err(Error::Moved {
            from: began.clone(),
            to: primary.clone(),
        }),
        Some(_) | None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_subscription_lost_before_it_yields_resumes_where_it_began_and_then_after_its_last_item() {
        let (three, five) = (Offset::from(3), Offset::from(5));
        for start in [Start::All, Start::Newest, Start::After(five)] {
            assert_eq!(resumed_at(start, Offset::ZERO, false), start);
        }
        assert_eq!(resumed_at(Start::All, three, true), Start::After(three));
        assert_eq!(resumed_at(Start::Newest, three, true), Start::After(three));
        assert_eq!(
            resumed_at(Start::After(five), three, true),
            Start::After(five)
        );
        let seven = Offset::from(7);
        assert_eq!(
            resumed_at(Start::After(five), seven, true),
            Start::After(seven)
        );
    }
}
