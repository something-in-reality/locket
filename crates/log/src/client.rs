//! [`Log`], the handle through which one principal of any kernel reaches the log. Its only write
//! is an append, and its only read is a subscription, whose [`Items`] are a stream.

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

/// The delays before a subscription is reopened after each consecutive transient failure. They
/// start at a tenth of a second and double up to ten seconds, with no limit on retries.
const WAITS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_millis(100))
    .with_max_delay(Duration::from_secs(10))
    .without_max_times();

/// The log as one principal reaches it. Every append is made as its author, and every read is
/// admitted by its author's grants. Cheap to clone.
///
/// Each request goes to one `log` host: first the one that last responded, then each in the
/// declaration's order. That host performs an append if it is the leader, and otherwise forwards
/// it to the leader; only the leader serves a subscription. A read is linearizable at the moment
/// it begins.
///
/// It implements the log's two operations, [`schema::log::Log`]. An append returns once and
/// classifies its failure: [`Error::Unavailable`] if no leading `log` host responded, so a
/// request made over one responds `retry`. Every read waits for the log and resumes on its own;
/// this covers a subscription and a key's newest event, which is the subscription's fold up to
/// the first bookmark. Its [`Items`] are reopened after each transient failure, and a caller that
/// needs a deadline sets it on its own call.
#[derive(Clone)]
pub struct Log {
    inner: Arc<Client>,
    author: Principal,
}

/// The state shared by the [`Log`]s of one kernel.
struct Client {
    /// The kernel's host; `None` for the operator's kernel.
    host: Option<String>,
    /// The `log` hosts, as the newest declaration lists them, and how they are reached.
    hosts: Hosts,
    /// The server on this host, which is reached directly while it is open.
    local: watch::Receiver<Weak<Inner>>,
    /// The `log` host to send to first: the one that last responded, or the one after the `log`
    /// host that last could not be reached.
    first: Mutex<Option<String>>,
}

impl Log {
    /// Returns the log of the kernel of `host` (`None` for the operator's kernel) as `author`
    /// reaches it. Its `log` hosts are those listed by `hosts`, and its own server is the one in
    /// `local`, following changes to each.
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

    /// Returns the author of the log's appends and reads.
    #[must_use]
    pub fn author(&self) -> &Principal {
        &self.author
    }

    /// Returns the topic of `E`, reached through this log.
    #[must_use]
    pub fn topic<E: schema::Event>(&self) -> Topic<E, Log> {
        Topic::from(self.clone())
    }

    /// Returns the request the author sends a `log` host to subscribe to `topic` from `start`,
    /// limited to `key` if given.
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

    /// Appends either all of `puts` or none, at consecutive offsets, and returns the first offset,
    /// or the conflict of the first put whose condition does not hold.
    ///
    /// # Errors
    ///
    /// [`Error::PermissionDenied`] if the author may not write a put's topic;
    /// [`Error::KeyDenied`] if it may not write a put's key;
    /// [`Error::Stale`] if the leader rejected either under an older declaration than this
    /// kernel's;
    /// [`Error::Rejected`] if a key, a value or the batch exceeds its limit;
    /// [`Error::Unavailable`] if no leading store responded, in which case the puts may still be
    /// appended.
    async fn append(&self, puts: Vec<Put>) -> Result<Result<Offset, Conflict>> {
        let request = Request::Append {
            author: self.author.clone(),
            puts,
        };
        self.inner.append(&encode(&request)).await
    }

    /// Subscribes to `topic`, or only to its key `key`, from `start`, on the first `log` host
    /// that admits the subscription. The items are the stored events, a bookmark, then each
    /// appended batch and its bookmark, for as long as the items are kept.
    ///
    /// While no `log` host responds, and after losing one, the subscription is reopened after the
    /// last item it yielded, with backoff, and repeats no item. It waits, so a caller that needs a
    /// deadline sets it on its own call. It ends after the first non-transient failure, which it
    /// yields: [`Error::PermissionDenied`] if the author may no longer read the topic under a
    /// declaration as new as this kernel's.
    ///
    /// # Errors
    ///
    /// [`Error::PermissionDenied`] if the author may not read `topic`.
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

    /// Writes a warning about the undecodable event to the kernel's trace.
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

/// The pages of a subscription that a `log` host admitted, each read on demand; the last is the
/// error that ends them.
type Pages = BoxStream<'static, Result<Vec<Item>>>;

impl Client {
    /// Returns the client of the kernel of `host` (`None` for the operator's kernel), whose `log`
    /// hosts are those listed by `hosts`, and whose own server is the one in `local`.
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

    /// Returns the `log` hosts in the order they are tried: the one to send to first, then the
    /// rest of `stores` in their order.
    fn order(&self, stores: &[String]) -> Vec<String> {
        let first = self.first().filter(|first| stores.contains(first));
        let rest = stores.iter().filter(|&store| Some(store) != first.as_ref());
        first.iter().chain(rest).cloned().collect()
    }

    /// Sends `request`, an append, to a `log` host and returns its response.
    ///
    /// A `log` host that knows no leader has done nothing, and is skipped. A host that cannot be
    /// reached ends the call, because its store may have performed the append.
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
    /// pages. A `log` host that cannot be reached, is not the leader, or cannot respond now is
    /// skipped.
    ///
    /// # Errors
    ///
    /// The rejection of a leading `log` host; [`Error::Unavailable`] if no host admits it.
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

    /// Opens the subscription `asked` on `host`: directly on its server if it is this host,
    /// otherwise on a stream of the endpoint, kept open until the pages are dropped.
    ///
    /// # Errors
    ///
    /// The host's rejection, and [`Failure::Unavailable`] if the host is not reached.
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

    /// Sends `request` to the log on `host`: directly to the server on this host, as this host's
    /// `log`, or to any other host over the endpoint.
    ///
    /// # Errors
    ///
    /// The errors of [`Client::local`], and the endpoint's error if another host is not reached.
    async fn send(&self, host: &str, request: &[u8]) -> io::Result<Vec<u8>> {
        match self.local(host).await {
            Some(local) => {
                let (server, own) = local?;
                Ok(server.handle(&own, request).await)
            }
            None => self.hosts.send(host, request).await,
        }
    }

    /// Returns this host's server once it is open, and this host's `log`, the principal that
    /// requests are made as; `None` if `host` is another host.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::NotConnected`] if this host's server is not open within [`DEADLINE`].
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

    /// Returns the `log` host to send to first.
    fn first(&self) -> Option<String> {
        self.first.lock().clone()
    }

    /// Sets `store` as the `log` host to send to first.
    fn set_first(&self, store: Option<String>) {
        *self.first.lock() = store;
    }
}

/// Returns the store after `host` in `stores`, wrapping from the last to the first.
fn following(stores: &[String], host: &str) -> Option<String> {
    let index = stores.iter().position(|store| store == host)?;
    stores.get((index + 1) % stores.len()).cloned()
}

/// Reads the next page from `answers`, the frames a `log` host sends in response to a
/// subscription.
///
/// # Errors
///
/// The failure with which the host ends the subscription, and [`Failure::Unavailable`] if the
/// stream ends or fails.
async fn page(answers: &mut Reader) -> Page {
    let cut = |error: &dyn fmt::Display| Failure::Unavailable(format!("stream cut: {error}"));
    let frame = answers.next().await.ok_or_else(|| cut(&"it ended"))?;
    let frame = frame.map_err(|error| cut(&error))?;
    decode::<Page>(&frame).map_err(|error| cut(&error))?
}

/// The items of a subscription that a `log` host admitted, each an [`Item`] of the topic. These are
/// the [`schema::log::Log::Items`] of a [`Log`], which a [`schema::log::Subscription`] reads.
///
/// A pending read of an item is kept across calls, so dropping a read before it returns loses no
/// item.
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

/// The source of a subscription's items: the pages of the `log` host that admitted it, reopened
/// after the last yielded item when they end.
struct Source {
    log: Log,
    /// The subscription request sent to a `log` host, from the offset after the last yielded
    /// item.
    asked: Subscribe,
    /// The pages of the `log` host that admitted the subscription, until they end.
    pages: Option<Pages>,
    /// The items read and not yet yielded.
    read: VecDeque<Item>,
    /// The last bookmark yielded.
    bookmark: Option<Offset>,
    /// The delays after consecutive transient failures.
    waits: ExponentialBackoff,
    /// The `log` hosts; a change to them ends a wait.
    hosts: Hosts,
}

impl Source {
    /// Returns the next item, opening the subscription if there are no pages, and reopening it
    /// after each transient failure.
    ///
    /// # Errors
    ///
    /// The first non-transient failure.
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
