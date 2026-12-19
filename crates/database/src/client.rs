//! [`Client`]: the database as one principal accesses it. On the primary's host it is served by
//! the primary, once it has started; on any other host each operation is forwarded to the
//! primary. A subscription is resumed after the last item it yielded when the primary is lost.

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
use schema::database::{Conflict, Hash, Item, Offset, Put, Start};
use schema::{Name, Principal, TopicName, Transient};
use tokio::sync::{mpsc, watch};
use tokio_util::task::AbortOnDropHandle;

use crate::Shared;
use crate::error::{Error, Result};
use crate::member::{Member, Role};
use crate::peer::{self, Delivery, Peers as _, function};
use crate::store::Appended;

/// A body's bytes, as a [`Client`] writes and reads them: chunks, ending with the writer's or the
/// reader's error where they are incomplete.
pub type Contents = BoxStream<'static, schema::Result<Bytes>>;

/// The longest an append or a read waits for the primary, and an append for the next chunk of its
/// bodies.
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
/// every read admitted by its grants.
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

/// The items of a subscription, read ahead by a task that ends when they are dropped.
pub struct Items {
    items: mpsc::Receiver<Result<Item>>,
    _task: AbortOnDropHandle<()>,
}

impl fmt::Debug for Items {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Items").finish_non_exhaustive()
    }
}

impl Items {
    /// Returns the items `task` sends on the channel whose receiver is `items`.
    pub(crate) fn new(
        items: mpsc::Receiver<Result<Item>>,
        task: tokio::task::JoinHandle<()>,
    ) -> Items {
        Items {
            items,
            _task: AbortOnDropHandle::new(task),
        }
    }

    /// Returns a channel for a subscription's items.
    pub(crate) fn channel() -> (mpsc::Sender<Result<Item>>, mpsc::Receiver<Result<Item>>) {
        mpsc::channel(BUFFERED)
    }
}

impl Stream for Items {
    type Item = Result<Item>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Item>>> {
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
        batch: Vec<Put<Contents>>,
    ) -> Result<std::result::Result<Offset, Conflict>> {
        let (shared, author, serial) =
            (Arc::clone(&self.shared), self.author.clone(), self.serial());
        let (read, reads) = watch::channel(());
        let batch = (batch.into_iter())
            .map(|put| put.map_body(|contents| flowing(contents, read.clone())))
            .collect();
        drop(read);
        let appended: BoxFuture<'static, _> = Box::pin(async move {
            let appended = async {
                match local(&shared).await {
                    Some(member) => member.append(author, batch).await,
                    None => forward_append(&shared, &author, batch, serial).await,
                }
            };
            tokio::select! {
                appended = appended => appended,
                () = stalled(reads) => Err(Error::unavailable("no answer, and no chunk of a body read, within a minute")),
            }
        });
        appended.await
    }

    async fn subscribe(&self, topic: &TopicName, key: Option<&str>, start: Start) -> Result<Items> {
        let request = peer::Subscribe {
            author: self.author.clone(),
            topic: topic.clone(),
            key: key.map(str::to_owned),
            start,
        };
        let subscribed: BoxFuture<'static, _> =
            Box::pin(subscribe(Arc::clone(&self.shared), request));
        subscribed.await
    }

    async fn read(&self, hash: &Hash) -> Result<Contents> {
        let (shared, author, serial, hash) = (
            Arc::clone(&self.shared),
            self.author.clone(),
            self.serial(),
            *hash,
        );
        let read: BoxFuture<'static, _> = Box::pin(async move {
            let read = async {
                match local(&shared).await {
                    Some(member) => member.read(author, hash).await,
                    None => forward_read(&shared, &author, hash, serial).await,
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
}

/// Returns the primary of this host, waiting for it while the declaration makes the host the
/// primary and it has not started; or `None` where the host is not the primary, so the operation
/// is forwarded.
async fn local(shared: &Shared) -> Option<Arc<Member>> {
    let mut members = shared.member.subscribe();
    loop {
        let member = members.borrow_and_update().clone();
        if let Some(member) = member.filter(|member| member.role == Role::Primary) {
            return Some(member);
        }
        let declaration = shared.declaration()?;
        if Role::of(&declaration, shared.host.as_ref()) != Some(Role::Primary) {
            return None;
        }
        if members.changed().await.is_err() {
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
        .ok_or_else(|| Error::unavailable("no declaration"))?;
    Ok(declaration.database.clone())
}

/// Forwards `batch` by `author` to the primary, and returns its answer, as the instance holding
/// the declaration of `serial` returns it. A failure to reach the primary is not tried again: the
/// batch may have been appended.
async fn forward_append(
    shared: &Shared,
    author: &Principal,
    batch: Vec<Put<Contents>>,
    serial: Option<u64>,
) -> Result<Appended> {
    let declaration = shared
        .declaration()
        .ok_or_else(|| Error::unavailable("no declaration"))?;
    crate::admit::append(&declaration, author, &batch)?;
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
    let append = peer::Append {
        author: author.clone(),
        batch: puts,
    };
    let response = shared
        .kernel()?
        .request(&primary, function::APPEND, peer::message(&append, streams))
        .await;
    Ok(peer::answer::<Appended>(response, serial)?.0)
}

/// Forwards the read of the body `hash` by `author` to the primary, again after each of [`WAITS`]
/// until it answers, and returns the body, verified again as it is read here.
async fn forward_read(
    shared: &Shared,
    author: &Principal,
    hash: Hash,
    serial: Option<u64>,
) -> Result<Contents> {
    let read = move || async move {
        let primary = primary(shared)?;
        let read = peer::Read {
            author: author.clone(),
            hash,
        };
        let response = shared
            .kernel()?
            .request(&primary, function::READ, peer::message(&read, Vec::new()))
            .await;
        let ((), mut streams) = peer::answer::<()>(response, serial)?;
        let contents = streams
            .pop()
            .ok_or_else(|| Error::unavailable("the primary answered no body"))?;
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
/// again.
async fn subscribe(shared: Arc<Shared>, request: peer::Subscribe) -> Result<Items> {
    let mut served = serve(&shared, &request).await?;
    let (sender, receiver) = Items::channel();
    let task = tokio::spawn(async move {
        // The offset every yielded item is at or before, and the last bookmark yielded, if any:
        // the first bookmark is yielded even at offset zero, when the database holds no event.
        let (mut last, mut bookmarked) = (Offset::ZERO, None);
        let mut waits = WAITS.build();
        loop {
            let ended = match served.next().await {
                Some(Ok(item)) => {
                    let item = match item {
                        Item::Event(event) if event.offset > last => {
                            last = event.offset;
                            Item::Event(event)
                        }
                        Item::Bookmark(bookmark)
                            if bookmarked.is_none_or(|bookmarked| bookmark > bookmarked)
                                && bookmark >= last =>
                        {
                            (last, bookmarked) = (bookmark, Some(bookmark));
                            Item::Bookmark(bookmark)
                        }
                        Item::Event(_) | Item::Bookmark(_) => continue,
                    };
                    waits = WAITS.build();
                    if sender.send(Ok(item)).await.is_err() {
                        return;
                    }
                    continue;
                }
                Some(Err(Error::Unavailable(error))) => error.to_string(),
                Some(Err(error)) => {
                    drop(sender.send(Err(error)).await);
                    return;
                }
                None => "the primary ended it".to_owned(),
            };
            tracing::debug!("subscription to `{}` lost: {ended}", request.topic);
            tokio::time::sleep(waits.next().expect("the waits are without end")).await;
            let resumed = peer::Subscribe {
                start: Start::After(last),
                ..request.clone()
            };
            match serve(&shared, &resumed).await {
                Ok(resumed) => served = resumed,
                Err(error) => {
                    drop(sender.send(Err(error)).await);
                    return;
                }
            }
        }
    });
    Ok(Items::new(receiver, task))
}

/// Returns the items of `request` from the primary, on this host or another, attempted again after
/// each of [`WAITS`] while it does not answer.
///
/// # Errors
///
/// Returns a refusal other than [`Error::Unavailable`].
async fn serve(shared: &Shared, request: &peer::Subscribe) -> Result<Served> {
    let served = move || async move {
        match local(shared).await {
            Some(member) => {
                let peer::Subscribe {
                    author,
                    topic,
                    key,
                    start,
                } = request.clone();
                let items = member.subscribe(author, topic, key, start);
                items.map(|items| items.boxed())
            }
            None => forwarded(shared, request).await,
        }
    };
    served
        .retry(WAITS)
        .sleep(tokio::time::sleep)
        .when(Error::is_unavailable)
        .notify(|error, _| tracing::debug!("failed to subscribe to `{}`: {error}", request.topic))
        .await
}

/// Sends `request` to the primary on another host, and returns the items it serves.
///
/// # Errors
///
/// Returns the primary's refusal, and [`Error::Unavailable`] where it does not answer.
async fn forwarded(shared: &Shared, request: &peer::Subscribe) -> Result<Served> {
    let primary = primary(shared)?;
    let message = peer::message(request, Vec::new());
    let response = shared
        .kernel()?
        .request(&primary, function::SUBSCRIBE, message)
        .await;
    let serial = shared.declaration().map(|declaration| declaration.serial);
    let ((), mut streams) = peer::answer::<()>(response, serial)?;
    let items = streams
        .pop()
        .ok_or_else(|| Error::unavailable("the primary answered no items"))?;
    let deliveries = net::unframed::<Delivery>(items);
    let items = deliveries.map(move |delivery| match delivery {
        Ok(Delivery::Item(item)) => Ok(item),
        Ok(Delivery::End(refusal)) => Err(refusal.error(serial)),
        Err(error) => Err(Error::unavailable(error)),
    });
    Ok(items.boxed())
}
