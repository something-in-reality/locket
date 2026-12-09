//! [`Log`], the log as one principal of any kernel reaches it.

use std::fmt;
use std::io;
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use futures::stream::{self, Stream};
use schema::native::LOG;
use schema::{Name, Placement, Principal, Topic};
use serde::de::DeserializeOwned;
use tokio::sync::watch;

use crate::Peers;
use crate::consensus::encode;
use crate::error::{Error, Failure, Result};
use crate::event::{Configuration, Event, Offset, Put};
use crate::server::Inner;
use crate::wire::{Operation, Request, Transport};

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
    stores: watch::Receiver<Configuration>,
    peers: Arc<dyn Transport>,
    /// The server on this host, which is reached without `peers`, while it is open.
    local: watch::Receiver<Weak<Inner>>,
    /// The store host to ask first: the one that last answered, or the one after the store host
    /// that last could not be reached.
    first: Mutex<Option<String>>,
}

impl Log {
    /// Returns the log as `author` reaches it, whose store hosts are `stores` in the
    /// declaration's order, reached through `peers`.
    #[must_use]
    pub fn new(author: Principal, stores: Vec<String>, peers: impl Peers) -> Log {
        let configuration = Configuration {
            members: stores,
            ..Configuration::default()
        };
        let local = watch::channel(Weak::new()).1;
        let stores = watch::channel(configuration).1;
        Log {
            inner: Client::following(None, stores, Arc::new(peers), local),
            author,
        }
    }

    /// Returns the log as `author`, of the server's host, reaches it.
    pub(crate) fn local(inner: &Arc<Inner>, author: Principal) -> Log {
        let stores = inner.configuration();
        let local = watch::channel(Arc::downgrade(inner)).1;
        let host = Some(inner.host().to_owned());
        Log {
            inner: Client::following(host, stores, inner.peers(), local),
            author,
        }
    }

    /// Returns the log of the kernel of `host`, `None` for the operator's, as `author` reaches
    /// it: its store hosts are the members `stores` holds, and its own server the one `local`
    /// holds, as each changes.
    pub(crate) fn following(
        author: Principal,
        host: Option<&str>,
        stores: watch::Receiver<Configuration>,
        peers: Arc<dyn Transport>,
        local: watch::Receiver<Weak<Inner>>,
    ) -> Log {
        Log {
            inner: Client::following(host.map(str::to_owned), stores, peers, local),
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
    pub async fn get(&self, topic: &Topic, key: &str) -> Result<Option<Event>> {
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
        topic: &Topic,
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
    pub async fn range(&self, topic: &Topic, from: Offset, limit: usize) -> Result<Vec<Event>> {
        let operation = Operation::Range {
            topic: topic.clone(),
            from,
            limit,
        };
        self.call(operation, true).await
    }

    /// Waits for the topic's first event at or after `from`.
    ///
    /// # Errors
    ///
    /// As [`Log::get`].
    pub async fn next(&self, topic: &Topic, from: Offset) -> Result<Event> {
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

    /// Returns each event of `topic` from `from`, in order, as it is appended. It ends after the
    /// first error, which it yields.
    pub fn follow(
        &self,
        topic: &Topic,
        from: Offset,
    ) -> impl Stream<Item = Result<Event>> + Send + 'static + use<> {
        let state = Some((self.clone(), topic.clone(), from));
        stream::unfold(state, |state| async move {
            let (log, topic, from) = state?;
            match log.next(&topic, from).await {
                Ok(event) => {
                    let after = event.offset.next();
                    Some((Ok(event), Some((log, topic, after))))
                }
                Err(error) => Some((Err(error), None)),
            }
        })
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
            .field("stores", &self.inner.stores.borrow().members)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Returns the client of the kernel of `host`, `None` for the operator's, whose store hosts
    /// are the members `stores` holds, and whose own server is the one `local` holds.
    fn following(
        host: Option<String>,
        stores: watch::Receiver<Configuration>,
        peers: Arc<dyn Transport>,
        local: watch::Receiver<Weak<Inner>>,
    ) -> Arc<Client> {
        Arc::new(Client {
            host,
            stores,
            peers,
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
        let stores = self.stores.borrow().members.clone();
        let first = self.first().filter(|first| stores.contains(first));
        let order = first
            .iter()
            .chain(stores.iter().filter(|&store| Some(store) != first.as_ref()));
        let mut reason = String::from("no store host is configured");
        for host in order {
            match self.send(host, request.clone()).await {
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
    /// `log`, any other through the peers.
    async fn send(&self, host: &str, request: Vec<u8>) -> io::Result<Vec<u8>> {
        let local = self.local.borrow().upgrade();
        if let Some(own) = &self.host
            && host == own
            && let Some(server) = local
        {
            let from = Principal::Component(Placement {
                component: Name::from_static(LOG),
                host: own.parse().map_err(io::Error::other)?,
            });
            return Ok(server.handle(&from, request).await);
        }
        self.peers.send(host, request).await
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
