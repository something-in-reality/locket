//! [`Log`], the log as one principal of any kernel reaches it: its write, an append, and its one
//! read, a subscription, whose [`Items`] are a stream.

use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Weak};
use std::task::{Context, Poll};
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBackoff, ExponentialBuilder};
use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream, Stream};
use parking_lot::Mutex;
use schema::log::{Conflict, Item, Start, Topic};
use schema::native::LOG;
use schema::{Name, Placement, Principal, TopicName, Transient as _};
use tokio::sync::watch;

use crate::consensus::{decode, encode};
use crate::error::{Error, Failure, Result};
use crate::event::{Offset, Put};
use crate::server::{DEADLINE, Inner};
use crate::wire::{Hosts, Page, Reader, Request, Subscribe};

/// The waits before a subscription is opened again after each transient failure in a row: from a
/// tenth of a second, doubled, up to ten seconds, without end.
const WAITS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_millis(100))
    .with_max_delay(Duration::from_secs(10))
    .without_max_times();

/// The log as one principal reaches it: every append is its author's, every read admitted by its
/// author's grants. Cheap to clone.
///
/// Each request goes to one `log` host: first the one that last answered, then each in the
/// declaration's order. An append is led by it or forwarded to the leader; a subscription is
/// served by the leader alone. A read is linearizable as it begins.
///
/// It is the log's two verbs, [`schema::log::Log`]. An append answers once and classes its
/// failure: [`Error::Unavailable`] where no `log` host that leads answered, so a request over one
/// answers `retry`. Every read waits for the log and resumes itself: a subscription, and a key's
/// newest event, its fold to the first bookmark. Its [`Items`] are opened again after each
/// transient failure, and a caller that needs a deadline states it at its call.
#[derive(Clone)]
pub struct Log {
    inner: Arc<Client>,
    author: Principal,
}

/// What the [`Log`]s of one kernel share.
struct Client {
    /// The host the kernel is of; `None` for the operator's.
    host: Option<String>,
    /// The `log` hosts, as the newest declaration lists them, and how they are reached.
    hosts: Hosts,
    /// The server on this host, which is reached directly, while it is open.
    local: watch::Receiver<Weak<Inner>>,
    /// The `log` host to ask first: the one that last answered, or the one after the `log` host
    /// that last could not be reached.
    first: Mutex<Option<String>>,
}

impl Log {
    /// Returns the log of the kernel of `host`, `None` for the operator's, as `author` reaches
    /// it: its `log` hosts are those `hosts` lists, and its own server the one `local` holds, as
    /// each changes.
    pub(crate) fn following(
        author: Principal,
        host: Option<&str>,
        hosts: Hosts,
        local: watch::Receiver<Weak<Inner>>,
    ) -> Log {
        Log {
            inner: Client::following(host.map(str::to_owned), hosts, local),
            author,
        }
    }

    /// Returns the log, through the same `log` hosts, as `author` reaches it.
    #[must_use]
    pub fn by(&self, author: Principal) -> Log {
        Log {
            inner: self.inner.clone(),
            author,
        }
    }

    /// Returns whom the log's appends and reads are of.
    #[must_use]
    pub fn author(&self) -> &Principal {
        &self.author
    }

    /// Returns `E`'s topic, as this log reaches it.
    #[must_use]
    pub fn topic<E: schema::Event>(&self) -> Topic<E, Log> {
        Topic::from(self.clone())
    }

    /// Returns the subscription to `topic` from `start`, of `key` alone where given, as the
    /// author asks a `log` host for it.
    fn asked(&self, topic: &TopicName, key: Option<&str>, start: Start) -> Subscribe {
        Subscribe {
            author: self.author.clone(),
            topic: topic.clone(),
            key: key.map(str::to_owned),
            start,
            from: Offset::default(),
        }
    }
}

impl schema::log::Log for Log {
    type Error = Error;
    type Items = Items;

    /// Appends `puts`, every one or none, at consecutive offsets, and returns the first; or the
    /// conflict of the first put whose condition does not hold.
    ///
    /// # Errors
    ///
    /// [`Error::PermissionDenied`] if the author does not write a put's topic;
    /// [`Error::KeyDenied`] if it may not write a put's key;
    /// [`Error::Stale`] if the leader refused either by an older declaration than this kernel's;
    /// [`Error::Rejected`] if a key, a value or the batch is past its limit;
    /// [`Error::Unavailable`] if no store that leads answered, where the puts may still be
    /// appended.
    async fn append(&self, puts: Vec<Put>) -> Result<Result<Offset, Conflict>> {
        let request = Request::Append {
            author: self.author.clone(),
            puts,
        };
        self.inner.append(&encode(&request)).await
    }

    /// Subscribes to `topic`, or to its key `key` alone, from `start`, on the first `log` host
    /// that admits it: the events it holds, a bookmark, then each batch appended and its
    /// bookmark, for as long as the items are held.
    ///
    /// While no `log` host answers, and across the loss of one, the subscription is opened again
    /// after the last item it yielded, with backoff, and repeats none: it waits, and a caller
    /// that needs a deadline states it at its call. It ends after the first failure that is not
    /// transient, which it yields: [`Error::PermissionDenied`] where the author no longer reads
    /// the topic by a declaration as new as this kernel's.
    ///
    /// # Errors
    ///
    /// [`Error::PermissionDenied`] if the author does not read `topic`.
    fn subscribe(
        &self,
        topic: &TopicName,
        key: Option<&str>,
        start: Start,
    ) -> impl Future<Output = Result<Items>> {
        let mut source = Source {
            hosts: self.inner.hosts.watching(),
            asked: self.asked(topic, key, start),
            log: self.clone(),
            pages: None,
            read: VecDeque::new(),
            bookmark: None,
            waits: WAITS.build(),
        };
        let admitted: BoxFuture<'static, Result<Items>> = Box::pin(async move {
            let first = source.item().await?;
            let rest = stream::unfold(Some(source), |source| async move {
                let mut source = source?;
                match source.item().await {
                    Ok(item) => Some((Ok(item), Some(source))),
                    Err(error) => Some((Err(error), None)),
                }
            });
            let items = stream::once(std::future::ready(Ok(first))).chain(rest);
            Ok(Items {
                items: items.boxed(),
            })
        });
        admitted
    }

    /// Writes a warning of the event to the kernel's trace.
    fn undecodable(topic: &TopicName, end: Offset, error: &postcard::Error) {
        tracing::warn!(%topic, %end, %error, "event does not match its topic's type");
    }
}

impl fmt::Debug for Log {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Log")
            .field("author", &self.author)
            .field("stores", &self.inner.hosts.stores())
            .finish_non_exhaustive()
    }
}

/// The pages of a subscription a `log` host admitted, each read as it is asked for; the last is
/// the error that ends them.
type Pages = BoxStream<'static, Result<Vec<Item>>>;

impl Client {
    /// Returns the client of the kernel of `host`, `None` for the operator's, whose `log` hosts
    /// are those `hosts` lists, and whose own server is the one `local` holds.
    fn following(
        host: Option<String>,
        hosts: Hosts,
        local: watch::Receiver<Weak<Inner>>,
    ) -> Arc<Client> {
        Arc::new(Client {
            host,
            hosts,
            local,
            first: Mutex::new(None),
        })
    }

    /// Returns the `log` hosts in the order they are asked: the one to ask first, then each
    /// other of `stores` in its order.
    fn order(&self, stores: &[String]) -> Vec<String> {
        let first = self.first().filter(|first| stores.contains(first));
        let rest = stores.iter().filter(|&store| Some(store) != first.as_ref());
        first.iter().chain(rest).cloned().collect()
    }

    /// Asks a `log` host `request`, an append, and returns its answer.
    ///
    /// A `log` host that knows no leader did nothing, and is passed over. One that cannot be
    /// reached ends the call, as the store may have appended what it was asked.
    async fn append(&self, request: &[u8]) -> Result<Result<Offset, Conflict>> {
        let stores = self.hosts.stores();
        let mut reason = String::from("no store host is configured");
        for host in self.order(&stores) {
            match self.send(&host, request).await {
                Ok(answer) => {
                    type Answer = Result<Result<Offset, Conflict>, Failure>;
                    let answer = postcard::from_bytes::<Answer>(&answer);
                    match answer.map_err(Error::Decode)? {
                        Err(Failure::Leaderless(leaderless)) => {
                            reason = leaderless;
                            self.set_first(following(&stores, &host));
                        }
                        answer => {
                            self.set_first(Some(host));
                            return answer.map_err(|failure| failure.read(self.hosts.serial()));
                        }
                    }
                }
                Err(error) => {
                    reason = format!("failed to reach `{host}`: {error}");
                    self.set_first(following(&stores, &host));
                    break;
                }
            }
        }
        Err(Error::unavailable(reason))
    }

    /// Opens the subscription `asked` on the first `log` host that admits it, and returns its
    /// pages. A `log` host that cannot be reached, does not lead or cannot answer now is passed
    /// over.
    ///
    /// # Errors
    ///
    /// The refusal of a `log` host that leads; [`Error::Unavailable`] where none admits it.
    async fn subscribe(&self, asked: &Subscribe) -> Result<Pages> {
        let stores = self.hosts.stores();
        let mut reason = String::from("no store host is configured");
        for host in self.order(&stores) {
            match self.admit(&host, asked).await {
                Ok(pages) => {
                    self.set_first(Some(host));
                    return Ok(pages);
                }
                Err(Failure::Leaderless(passed) | Failure::Unavailable(passed)) => {
                    reason = passed;
                    self.set_first(following(&stores, &host));
                }
                Err(refused) => return Err(refused.read(self.hosts.serial())),
            }
        }
        Err(Error::unavailable(reason))
    }

    /// Opens the subscription `asked` on `host`: on its server directly where it is this host,
    /// any other on a stream of the endpoint, held open until the pages are dropped.
    ///
    /// # Errors
    ///
    /// The host's refusal, and [`Failure::Unavailable`] where it is not reached.
    async fn admit(&self, host: &str, asked: &Subscribe) -> Result<Pages, Failure> {
        let unreached = |error: &dyn fmt::Display| {
            Failure::Unavailable(format!("failed to reach `{host}`: {error}"))
        };
        let hosts = self.hosts.clone();
        let read = move |failure: Failure| failure.read(hosts.serial());
        if let Some(local) = self.local(host).await {
            let (server, own) = local.map_err(|error| unreached(&error))?;
            let pages = server.subscribe(&own, asked.clone()).await?;
            return Ok(pages.map(move |page| page.map_err(&read)).boxed());
        }
        let request = encode(&Request::Subscribe(asked.clone()));
        let opened = self.hosts.open(host, &request).await;
        let (requests, mut answers) = opened.map_err(|error| unreached(&error))?;
        page(&mut answers).await?;
        let pages = stream::unfold(Some((requests, answers)), move |stream| {
            let read = read.clone();
            async move {
                let (requests, mut answers) = stream?;
                match page(&mut answers).await {
                    Ok(items) => Some((Ok(items), Some((requests, answers)))),
                    Err(failure) => Some((Err(read(failure)), None)),
                }
            }
        });
        Ok(pages.boxed())
    }

    /// Sends `request` to the log on `host`: the server on this host directly, as this host's
    /// `log`, any other on the endpoint.
    ///
    /// # Errors
    ///
    /// As [`Client::local`], and the endpoint's error where another host is not reached.
    async fn send(&self, host: &str, request: &[u8]) -> io::Result<Vec<u8>> {
        match self.local(host).await {
            Some(local) => {
                let (server, own) = local?;
                Ok(server.handle(&own, request).await)
            }
            None => self.hosts.send(host, request).await,
        }
    }

    /// Returns this host's server once it is open, and this host's `log`, whom it is asked as;
    /// `None` where `host` is another host.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::NotConnected`] where this host's server is not open within
    /// [`DEADLINE`].
    async fn local(&self, host: &str) -> Option<io::Result<(Arc<Inner>, Principal)>> {
        let own = self.host.as_deref().filter(|&own| own == host)?;
        let mut local = self.local.clone();
        let opened = local.wait_for(|server| server.strong_count() > 0);
        drop(tokio::time::timeout(DEADLINE, opened).await);
        let server = local.borrow().upgrade().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotConnected, "this host's store is not open")
        });
        let own = own.parse::<Name>().map_err(io::Error::other);
        Some(server.and_then(|server| {
            let component = Name::from_static(LOG);
            let host = own?;
            Ok((server, Principal::Component(Placement { component, host })))
        }))
    }

    /// Returns the `log` host to ask first.
    fn first(&self) -> Option<String> {
        self.first.lock().clone()
    }

    /// Makes `store` the `log` host to ask first.
    fn set_first(&self, store: Option<String>) {
        *self.first.lock() = store;
    }
}

/// Returns the store after `host` in `stores`, the first after the last.
fn following(stores: &[String], host: &str) -> Option<String> {
    let index = stores.iter().position(|store| store == host)?;
    stores.get((index + 1) % stores.len()).cloned()
}

/// Reads the next page of `answers`, the frames a `log` host answers a subscription with.
///
/// # Errors
///
/// The failure the host ends the subscription with, and [`Failure::Unavailable`] where the
/// stream ends or fails.
async fn page(answers: &mut Reader) -> Page {
    let cut = |error: &dyn fmt::Display| Failure::Unavailable(format!("stream cut: {error}"));
    let frame = answers.next().await.ok_or_else(|| cut(&"it ended"))?;
    let frame = frame.map_err(|error| cut(&error))?;
    decode::<Page>(&frame).map_err(|error| cut(&error))?
}

/// The items of a subscription a `log` host admitted, each [`Item`] of the topic: the
/// [`schema::log::Log::Items`] of a [`Log`], which a [`schema::log::Subscription`] reads.
///
/// The read of an item is held across calls, so a read dropped before it returns loses no item.
pub struct Items {
    items: BoxStream<'static, Result<Item>>,
}

impl fmt::Debug for Items {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Items").finish_non_exhaustive()
    }
}

impl Stream for Items {
    type Item = Result<Item>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.items.poll_next_unpin(cx)
    }
}

/// Where a subscription's items come from: the pages of the `log` host that admitted it, opened
/// again after the last item yielded once they end.
struct Source {
    log: Log,
    /// What a `log` host is asked: the subscription, from the offset after the last item
    /// yielded.
    asked: Subscribe,
    /// The pages of the `log` host that admitted it, while they last.
    pages: Option<Pages>,
    /// The items read and not yet yielded.
    read: VecDeque<Item>,
    /// The last bookmark yielded.
    bookmark: Option<Offset>,
    /// The waits after the transient failures in a row.
    waits: ExponentialBackoff,
    /// The `log` hosts, whose change ends a wait.
    hosts: Hosts,
}

impl Source {
    /// Returns the next item, opening the subscription where no pages are held, again after
    /// each transient failure.
    ///
    /// # Errors
    ///
    /// The first failure that is not transient.
    async fn item(&mut self) -> Result<Item> {
        loop {
            match self.read.pop_front() {
                Some(Item::Bookmark(offset)) if self.bookmark >= Some(offset) => continue,
                Some(item) => {
                    self.asked.from = match &item {
                        Item::Event(event) => event.offset.next(),
                        Item::Bookmark(offset) => {
                            self.bookmark = Some(*offset);
                            *offset
                        }
                    };
                    return Ok(item);
                }
                None => {}
            }
            let read = match &mut self.pages {
                Some(pages) => pages.next().await,
                None => match self.log.inner.subscribe(&self.asked).await {
                    Ok(pages) => {
                        self.pages = Some(pages);
                        continue;
                    }
                    Err(error) => Some(Err(error)),
                },
            };
            match read {
                Some(Ok(page)) => {
                    self.waits = WAITS.build();
                    self.read.extend(page);
                }
                Some(Err(error)) if !error.is_transient() => return Err(error),
                Some(Err(_)) | None => {
                    self.pages = None;
                    let wait = self.waits.next().expect("the waits are without end");
                    tokio::select! {
                        () = tokio::time::sleep(wait) => {}
                        () = self.hosts.changed() => {}
                    }
                }
            }
        }
    }
}
