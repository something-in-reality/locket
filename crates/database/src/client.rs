//! [`Client`]: the database as one principal accesses it. On a member's host it is served by the
//! member, once it has started; on any other host each operation is forwarded to a member. A
//! subscription is resumed after the last item it yielded when the member serving it is lost.

use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBuilder};
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{Stream, StreamExt as _};
use schema::database::{Conflict, Hash, Item, Offset, Put, Start};
use schema::{Name, Principal, TopicName};
use tokio::sync::mpsc;
use tokio_util::task::AbortOnDropHandle;

use crate::Shared;
use crate::error::{Error, Result};
use crate::member::Member;
use crate::peer::{self, Appended, Delivery, Peers as _, function};

/// A body's bytes, as a [`Client`] writes and reads them: chunks, ending with the writer's or the
/// reader's error where they are incomplete.
pub type Contents = BoxStream<'static, schema::Result<Bytes>>;

/// The longest a forwarded append or read waits for a member.
const FORWARDED: Duration = Duration::from_secs(60);

/// The waits between attempts to reach a member: from a quarter of a second, doubling to ten
/// seconds.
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
        let appended: BoxFuture<'static, _> = Box::pin(async move {
            let appended = async {
                match local(&shared).await {
                    Some(member) => member.append(author, batch).await,
                    None => forward_append(&shared, &author, batch, serial).await,
                }
            };
            tokio::time::timeout(FORWARDED, appended)
                .await
                .unwrap_or_else(|elapsed| Err(Error::unavailable(elapsed)))
        });
        appended.await
    }

    async fn subscribe(&self, topic: &TopicName, key: Option<&str>, start: Start) -> Result<Items> {
        let request = peer::Subscribe {
            author: self.author.clone(),
            topic: topic.clone(),
            key: key.map(str::to_owned),
            start,
            after: None,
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

/// Returns the member of this host, waiting for it while the declaration makes the host a member
/// whose member has not started yet; or `None` where the host is no member, so the operation is
/// forwarded.
async fn local(shared: &Shared) -> Option<Arc<Member>> {
    let mut members = shared.member.subscribe();
    loop {
        if let Some(member) = members.borrow_and_update().clone() {
            return Some(member);
        }
        let declaration = shared.declaration();
        let host = shared.host.as_ref();
        let wanted = declaration.is_some_and(|declaration| {
            host.is_some_and(|host| {
                declaration.databases.contains(host) || declaration.replicas.contains(host)
            })
        });
        if !wanted {
            return None;
        }
        if members.changed().await.is_err() {
            return None;
        }
    }
}

/// Returns the members to forward to, the one that answered last first.
fn members(shared: &Shared) -> Result<Vec<Name>> {
    let declaration = shared
        .declaration()
        .ok_or_else(|| Error::unavailable("no declaration"))?;
    let mut members: Vec<Name> = (declaration.databases.iter())
        .chain(&declaration.replicas)
        .filter(|member| shared.host.as_ref() != Some(*member))
        .cloned()
        .collect();
    let preferred = shared.preferred.lock().clone();
    if let Some(at) =
        preferred.and_then(|preferred| members.iter().position(|member| *member == preferred))
    {
        members.rotate_left(at);
    }
    if members.is_empty() {
        return Err(Error::unavailable("no member"));
    }
    Ok(members)
}

/// Records whether `member` answered: the next request goes to it first if it did, and to the
/// next member if it did not.
fn answered(shared: &Shared, member: &Name, answered: bool) {
    let mut preferred = shared.preferred.lock();
    if answered {
        *preferred = Some(member.clone());
    } else if preferred.as_ref() == Some(member) {
        *preferred = None;
        if let Some(declaration) = shared.declaration() {
            let all: Vec<&Name> = declaration
                .databases
                .iter()
                .chain(&declaration.replicas)
                .collect();
            let next = all
                .iter()
                .position(|each| *each == member)
                .map(|at| all[(at + 1) % all.len()]);
            *preferred = next.cloned();
        }
    }
}

/// Forwards `batch` by `author` to a member, and returns its answer, as the instance holding the
/// declaration of `serial` returns it. A failure to reach the member is not tried again: the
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
    let member = members(shared)?.remove(0);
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
        .request(&member, function::APPEND, peer::message(&append, streams))
        .await;
    answered(shared, &member, response.is_ok());
    Ok(peer::answer::<Appended>(response, serial)?.0)
}

/// Forwards the read of the body `hash` by `author` to a member, trying each until one answers,
/// and returns the body, verified again as it is read here.
async fn forward_read(
    shared: &Shared,
    author: &Principal,
    hash: Hash,
    serial: Option<u64>,
) -> Result<Contents> {
    let mut waits = WAITS.build();
    loop {
        let member = members(shared)?.remove(0);
        let read = peer::Read {
            author: author.clone(),
            hash,
        };
        let response = shared
            .kernel()?
            .request(&member, function::READ, peer::message(&read, Vec::new()))
            .await;
        answered(shared, &member, response.is_ok());
        match peer::answer::<()>(response, serial) {
            Ok(((), mut streams)) if !streams.is_empty() => {
                return Ok(crate::bodies::verified(streams.remove(0), hash));
            }
            Ok(_) => return Err(Error::Invalid("a read answered no body".into())),
            Err(error @ Error::Unavailable(_)) => {
                tracing::debug!("failed to read body {hash} from `{member}`: {error}");
                tokio::time::sleep(waits.next().expect("the waits are without end")).await;
            }
            Err(error) => return Err(error),
        }
    }
}

/// The items of a subscription, as one member serves them.
type Served = BoxStream<'static, Result<Item>>;

/// Subscribes as `request` asks, and returns the items once a member admits the subscription: the
/// member of this host, or another. When the member serving them is lost, the items resume after
/// the last one yielded, at a member that admits them.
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
                None => "its member ended it".to_owned(),
            };
            tracing::debug!("subscription to `{}` lost: {ended}", request.topic);
            tokio::time::sleep(waits.next().expect("the waits are without end")).await;
            let resumed = peer::Subscribe {
                after: Some(last),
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

/// Returns the items of `request` from the member of this host, or from the first other member
/// that admits it, waiting while none does.
///
/// # Errors
///
/// Returns a refusal other than [`Error::Unavailable`].
async fn serve(shared: &Shared, request: &peer::Subscribe) -> Result<Served> {
    let mut waits = WAITS.build();
    loop {
        let served = match local(shared).await {
            Some(member) => {
                let peer::Subscribe {
                    author,
                    topic,
                    key,
                    start,
                    after,
                } = request.clone();
                let items = member.subscribe(author, topic, key, start, after).await;
                items.map(|items| items.boxed())
            }
            None => forwarded(shared, request).await,
        };
        match served {
            Ok(served) => return Ok(served),
            Err(Error::Unavailable(error)) => {
                tracing::debug!("failed to subscribe to `{}`: {error}", request.topic);
                tokio::time::sleep(waits.next().expect("the waits are without end")).await;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Sends `request` to the first other member, and returns the items it serves.
///
/// # Errors
///
/// Returns the member's refusal, and [`Error::Unavailable`] where it does not answer.
async fn forwarded(shared: &Shared, request: &peer::Subscribe) -> Result<Served> {
    let member = members(shared)?.remove(0);
    let message = peer::message(request, Vec::new());
    let response = shared
        .kernel()?
        .request(&member, function::SUBSCRIBE, message)
        .await;
    answered(shared, &member, response.is_ok());
    let serial = shared.declaration().map(|declaration| declaration.serial);
    let ((), mut streams) = peer::answer::<()>(response, serial)?;
    if streams.is_empty() {
        return Err(Error::Invalid("a subscription answered no items".into()));
    }
    let deliveries = net::unframed::<Delivery>(streams.remove(0));
    let items = deliveries.map(move |delivery| match delivery {
        Ok(Delivery::Item(item)) => Ok(item),
        Ok(Delivery::End(refusal)) => Err(refusal.error(serial)),
        Err(error) => Err(Error::unavailable(error)),
    });
    Ok(items.boxed())
}
