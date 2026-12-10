//! [`Log`], the log as one principal of any kernel reaches it, and its one read of a topic,
//! [`Log::subscribe`], which [`Log::table`] folds.

use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::ops::Range;
use std::pin::pin;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use futures::StreamExt as _;
use futures::stream::{self, Stream};
use schema::declaration::Declaration;
use schema::native::LOG;
use schema::{Name, Placement, Principal, TopicName};
use serde::de::DeserializeOwned;
use tokio::sync::watch;

use crate::consensus::encode;
use crate::error::{Error, Failure, Result};
use crate::event::{Offset, Put, Record};
use crate::server::{DEADLINE, Inner};
use crate::table::{Item, Table};
use crate::wire::{Hosts, Operation, Request};

/// The most events one read of a subscription takes.
const PAGE: usize = 256;

/// The wait before a table subscribes again after its first transient failure; it doubles with
/// each failure after, up to [`LONGEST`].
const FIRST: Duration = Duration::from_millis(100);

/// The longest wait before a table subscribes again.
const LONGEST: Duration = Duration::from_secs(10);

/// The log as one principal reaches it: every append is its author's, every read admitted by its
/// author's grants. Cheap to clone.
///
/// Each request goes to one store host, which leads it or forwards it to the leader: first the
/// one that last answered, then each in the declaration's order. A read is linearizable.
#[derive(Clone)]
pub struct Log {
    inner: Arc<Client>,
    author: Principal,
}

/// What the [`Log`]s of one kernel share.
struct Client {
    /// The host the kernel is of; `None` for the operator's.
    host: Option<String>,
    /// The store hosts, as the newest declaration lists them, and how they are reached.
    hosts: Hosts,
    /// The server on this host, which is reached directly, while it is open.
    local: watch::Receiver<Weak<Inner>>,
    /// The store host to ask first: the one that last answered, or the one after the store host
    /// that last could not be reached.
    first: Mutex<Option<String>>,
}

impl Log {
    /// Returns the log as `author` reaches it from a kernel that keeps no store: the store hosts
    /// each declaration `declaration` holds lists, in its order, reached on `endpoint`.
    #[must_use]
    pub fn new(
        author: Principal,
        endpoint: net::Endpoint,
        declaration: watch::Receiver<Option<Arc<Declaration>>>,
    ) -> Log {
        let local = watch::channel(Weak::new()).1;
        let hosts = Hosts::new(endpoint, declaration);
        Log {
            inner: Client::following(None, hosts, local),
            author,
        }
    }

    /// Returns the log as `author`, of the server's host, reaches it.
    pub(crate) fn local(inner: &Arc<Inner>, author: Principal) -> Log {
        let local = watch::channel(Arc::downgrade(inner)).1;
        let host = Some(inner.host().to_owned());
        Log {
            inner: Client::following(host, inner.hosts(), local),
            author,
        }
    }

    /// Returns the log of the kernel of `host`, `None` for the operator's, as `author` reaches
    /// it: its store hosts are those `hosts` lists, and its own server the one `local` holds, as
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

    /// Returns the log, through the same store hosts, as `author` reaches it.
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

    /// Appends `puts`, every one or none, at consecutive offsets, and returns their offsets.
    ///
    /// # Errors
    ///
    /// [`Error::Conflict`] if a put's condition does not hold; [`Error::Refused`] if the author
    /// does not append to a put's topic, or a key is empty or too long; [`Error::Unavailable`]
    /// if no store that leads answered, where the puts may still be appended.
    pub async fn append(&self, puts: Vec<Put>) -> Result<Range<Offset>> {
        self.call(Operation::Append(puts), false).await
    }

    /// Returns the newest event of `key` on `topic`, or `None` where the key holds none. The
    /// empty key's newest event is the topic's newest event with no key.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] if the author does not read `topic`; [`Error::Unavailable`] if no
    /// store that leads answered.
    pub async fn get(&self, topic: &TopicName, key: &str) -> Result<Option<Record>> {
        let operation = Operation::Get {
            topic: topic.clone(),
            key: key.to_owned(),
        };
        self.call(operation, true).await
    }

    /// Returns up to `limit` of the keys of `topic` whose newest event holds a value, in order,
    /// after `after` where given; the empty key first, where an event with no key holds one.
    ///
    /// # Errors
    ///
    /// As [`Log::get`].
    pub async fn keys(
        &self,
        topic: &TopicName,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<String>> {
        let operation = Operation::Keys {
            topic: topic.clone(),
            after: after.map(str::to_owned),
            limit,
        };
        self.call(operation, true).await
    }

    /// Returns up to `limit` of the topic's events from `from`, in order.
    ///
    /// # Errors
    ///
    /// As [`Log::get`].
    pub async fn range(
        &self,
        topic: &TopicName,
        from: Offset,
        limit: usize,
    ) -> Result<Vec<Record>> {
        let operation = Operation::Range {
            topic: topic.clone(),
            from,
            limit,
        };
        self.call(operation, true).await
    }

    /// Waits for the topic's first event at or after `from`.
    async fn next(&self, topic: &TopicName, from: Offset) -> Result<Record> {
        loop {
            let operation = Operation::Next {
                topic: topic.clone(),
                from,
            };
            if let Some(event) = self.call(operation, true).await? {
                return Ok(event);
            }
        }
    }

    /// Returns each event of `topic` from `from`, in order: those the topic holds, then
    /// [`Item::Live`], then each as it is appended. It ends after the first error, which it
    /// yields; a reader that outlasts a transient one subscribes again after the last event it
    /// took.
    pub fn subscribe(
        &self,
        topic: &TopicName,
        from: Offset,
    ) -> impl Stream<Item = Result<Item>> + Send + 'static + use<> {
        let state = Subscription {
            log: self.clone(),
            topic: topic.clone(),
            from,
            read: VecDeque::new(),
            held: false,
            live: false,
        };
        stream::unfold(Some(state), |state| async move {
            let mut state = state?;
            match state.item().await {
                Ok(item) => Some((Ok(item), Some(state))),
                Err(error) => Some((Err(error), None)),
            }
        })
    }

    /// Returns the table of `topic`: each key's newest event whose value is a `V`, once the
    /// events the topic holds are folded, then kept current while a receiver is held. After a
    /// transient failure it subscribes again with backoff; after another it holds what it folded.
    ///
    /// # Errors
    ///
    /// As [`Log::get`], where the events the topic holds are not read.
    pub async fn table<V>(&self, topic: &TopicName) -> Result<watch::Receiver<Table<V>>>
    where
        V: DeserializeOwned + Send + Sync + 'static,
    {
        let mut table = Table::default();
        let mut events = Box::pin(self.subscribe(topic, Offset::default()));
        while let Some(item) = events.next().await {
            match item? {
                Item::Record(event) => table.insert(event),
                Item::Live => break,
            }
        }
        let (sender, receiver) = watch::channel(table);
        let (log, topic) = (self.clone(), topic.clone());
        tokio::spawn(async move {
            tokio::select! {
                () = sender.closed() => {}
                () = keep(&log, &topic, events, &sender) => {}
            }
        });
        Ok(receiver)
    }

    /// Returns `E`'s topic, as this log reaches it.
    #[must_use]
    pub fn topic<E: schema::Event>(&self) -> crate::Topic<E> {
        crate::Topic::new(self.clone())
    }

    /// Asks a store host `operation` on behalf of the author.
    async fn call<T: DeserializeOwned>(&self, operation: Operation, repeatable: bool) -> Result<T> {
        let request = Request::Log {
            author: self.author.clone(),
            operation,
        };
        self.inner.call(encode(&request), repeatable).await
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

impl Client {
    /// Returns the client of the kernel of `host`, `None` for the operator's, whose store hosts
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

    /// Asks a store host `request`, and returns its answer, a `T`.
    ///
    /// A store host that cannot be reached is passed over where `repeatable`; otherwise its
    /// failure ends the call, as the store may have done what it was asked. A store host that
    /// knows no leader did nothing, and is passed over.
    async fn call<T: DeserializeOwned>(&self, request: Vec<u8>, repeatable: bool) -> Result<T> {
        let stores = self.hosts.stores();
        let first = self.first().filter(|first| stores.contains(first));
        let order = first
            .iter()
            .chain(stores.iter().filter(|&store| Some(store) != first.as_ref()));
        let mut reason = String::from("no store host is configured");
        for host in order {
            match self.send(host, &request).await {
                Ok(answer) => {
                    let answer = postcard::from_bytes::<Result<T, Failure>>(&answer);
                    match answer.map_err(Error::Wire)? {
                        Err(Failure::Leaderless(leaderless)) => {
                            reason = leaderless;
                            self.set_first(following(&stores, host));
                        }
                        answer => {
                            self.set_first(Some(host.clone()));
                            return answer.map_err(Error::from);
                        }
                    }
                }
                Err(error) => {
                    reason = format!("failed to reach `{host}`: {error}");
                    self.set_first(following(&stores, host));
                    if !repeatable {
                        break;
                    }
                }
            }
        }
        Err(Error::Unavailable { reason })
    }

    /// Sends `request` to the log on `host`: the server on this host directly, as this host's
    /// `log`, once it is open, any other on the endpoint.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::NotConnected`] where this host's server is not open within
    /// [`DEADLINE`]; the endpoint's error where another host is not reached.
    async fn send(&self, host: &str, request: &[u8]) -> io::Result<Vec<u8>> {
        let Some(own) = self.host.as_deref().filter(|&own| own == host) else {
            return self.hosts.send(host, request).await;
        };
        let mut local = self.local.clone();
        let opened = local.wait_for(|server| server.strong_count() > 0);
        drop(tokio::time::timeout(DEADLINE, opened).await);
        let server = local.borrow().upgrade().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotConnected, "this host's store is not open")
        })?;
        let from = Principal::Component(Placement {
            component: Name::from_static(LOG),
            host: own.parse().map_err(io::Error::other)?,
        });
        Ok(server.handle(&from, request).await)
    }

    /// Returns the store host to ask first.
    fn first(&self) -> Option<String> {
        self.first
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Makes `store` the store host to ask first.
    fn set_first(&self, store: Option<String>) {
        *self.first.lock().unwrap_or_else(PoisonError::into_inner) = store;
    }
}

/// Returns the store after `host` in `stores`, the first after the last.
fn following(stores: &[String], host: &str) -> Option<String> {
    let index = stores.iter().position(|store| store == host)?;
    stores.get((index + 1) % stores.len()).cloned()
}

/// A subscription's place in its topic: the events read and not yet yielded, and whether the
/// events the topic held are read and yielded.
struct Subscription {
    log: Log,
    topic: TopicName,
    /// The offset the next read begins at.
    from: Offset,
    read: VecDeque<Record>,
    /// Whether the last page read held every event the topic held.
    held: bool,
    /// Whether [`Item::Live`] is yielded.
    live: bool,
}

impl Subscription {
    /// Returns the next item: an event read, [`Item::Live`] once those the topic held are
    /// yielded, or the next event appended.
    async fn item(&mut self) -> Result<Item> {
        loop {
            if let Some(event) = self.read.pop_front() {
                self.from = event.offset.next();
                return Ok(Item::Record(event));
            }
            if self.live {
                let event = self.log.next(&self.topic, self.from).await?;
                self.from = event.offset.next();
                return Ok(Item::Record(event));
            }
            if self.held {
                self.live = true;
                return Ok(Item::Live);
            }
            let page = self.log.range(&self.topic, self.from, PAGE).await?;
            self.held = page.len() < PAGE;
            self.read.extend(page);
        }
    }
}

/// Folds into `table` each event of `topic` that `events`, a subscription of it, yields, and
/// subscribes again after the last event folded once a transient failure ends it, with backoff.
/// Returns after any other failure.
async fn keep<V: DeserializeOwned>(
    log: &Log,
    topic: &TopicName,
    events: impl Stream<Item = Result<Item>>,
    table: &watch::Sender<Table<V>>,
) {
    let mut failures = 0;
    let mut ended = fold(events, table, &mut failures).await;
    while ended.is_transient() {
        failures += 1;
        tokio::time::sleep(schema::backoff(FIRST, LONGEST, failures)).await;
        let from = table.borrow().end();
        ended = fold(log.subscribe(topic, from), table, &mut failures).await;
    }
    tracing::warn!(%topic, error = %ended, "table no longer follows its topic");
}

/// Folds into `table` each event `events` yields, and returns the error that ends it; clears
/// `failures` at each event.
async fn fold<V: DeserializeOwned>(
    events: impl Stream<Item = Result<Item>>,
    table: &watch::Sender<Table<V>>,
    failures: &mut u32,
) -> Error {
    let mut events = pin!(events);
    while let Some(item) = events.next().await {
        match item {
            Ok(Item::Record(event)) => {
                *failures = 0;
                table.send_modify(|table| table.insert(event));
            }
            Ok(Item::Live) => {}
            Err(error) => return error,
        }
    }
    Error::Unavailable {
        reason: String::from("the subscription ended"),
    }
}
