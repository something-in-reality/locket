//! [`Log`], the log as any host uses it.

use std::fmt;
use std::io;
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use serde::de::DeserializeOwned;
use tokio::sync::watch;

use crate::Peers;
use crate::consensus::encode;
use crate::error::{Error, Failure, Result};
use crate::event::{Configuration, Event, Offset, Put};
use crate::server::Inner;
use crate::topic::Topic;
use crate::wire::{Operation, Request, Transport};

/// The log as any host uses it. Cheap to clone.
///
/// Each request goes to one store host, which leads it or forwards it to the leader: first the
/// one that last answered, then each in the declaration's order. A read is linearizable.
#[derive(Clone)]
pub struct Log {
    inner: Arc<Client>,
}

/// What a [`Log`] holds.
struct Client {
    host: String,
    stores: watch::Receiver<Configuration>,
    peers: Arc<dyn Transport>,
    /// The server on this host, which is reached without `peers`, while it is open.
    local: watch::Receiver<Weak<Inner>>,
    /// The store host to ask first: the one that last answered, or the one after the store host
    /// that last could not be reached.
    first: Mutex<Option<String>>,
}

impl Log {
    /// Returns the log of `host`, whose store hosts are `stores` in the declaration's order,
    /// reached through `peers`.
    #[must_use]
    pub fn new(host: &str, stores: Vec<String>, peers: impl Peers) -> Log {
        let configuration = Configuration {
            members: stores,
            ..Configuration::default()
        };
        let local = watch::channel(Weak::new()).1;
        Log::following(
            host,
            watch::channel(configuration).1,
            Arc::new(peers),
            local,
        )
    }

    /// Returns the client of the server `inner`, whose store hosts are its members.
    pub(crate) fn local(inner: &Arc<Inner>) -> Log {
        let stores = inner.configuration();
        let local = watch::channel(Arc::downgrade(inner)).1;
        Log::following(inner.host(), stores, inner.peers(), local)
    }

    /// Returns the log of `host`, whose store hosts are the members `stores` holds, and whose own
    /// server is the one `local` holds, as each changes.
    pub(crate) fn following(
        host: &str,
        stores: watch::Receiver<Configuration>,
        peers: Arc<dyn Transport>,
        local: watch::Receiver<Weak<Inner>>,
    ) -> Log {
        Log {
            inner: Arc::new(Client {
                host: host.to_owned(),
                stores,
                peers,
                local,
                first: Mutex::new(None),
            }),
        }
    }

    /// Appends `puts` as `author`'s, every one or none, at consecutive offsets, and returns
    /// their offsets.
    ///
    /// # Errors
    ///
    /// [`Error::Conflict`] if a put's condition does not hold; [`Error::Refused`] if `author`
    /// does not append to a put's topic, or a key is empty or too long; [`Error::Unavailable`]
    /// if no store that leads answered, where the puts may still be appended.
    pub async fn append(&self, author: &str, puts: Vec<Put>) -> Result<Range<Offset>> {
        self.inner
            .call(author, Operation::Append(puts), false)
            .await
    }

    /// Returns the newest event of `key` on `topic`, or `None` where the key holds none. The
    /// empty key's newest event is the topic's newest event with no key.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] if `author` does not read `topic`; [`Error::Unavailable`] if no store
    /// that leads answered.
    pub async fn get(&self, author: &str, topic: &Topic, key: &str) -> Result<Option<Event>> {
        let operation = Operation::Get {
            topic: topic.clone(),
            key: key.to_owned(),
        };
        self.inner.call(author, operation, true).await
    }

    /// Returns up to `limit` of the keys of `topic` whose newest event holds a value, in order,
    /// after `after` where given; the empty key first, where an event with no key holds one.
    ///
    /// # Errors
    ///
    /// As [`Log::get`].
    pub async fn keys(
        &self,
        author: &str,
        topic: &Topic,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<String>> {
        let operation = Operation::Keys {
            topic: topic.clone(),
            after: after.map(str::to_owned),
            limit,
        };
        self.inner.call(author, operation, true).await
    }

    /// Returns up to `limit` of the topic's events from `from`, in order.
    ///
    /// # Errors
    ///
    /// As [`Log::get`].
    pub async fn range(
        &self,
        author: &str,
        topic: &Topic,
        from: Offset,
        limit: usize,
    ) -> Result<Vec<Event>> {
        let operation = Operation::Range {
            topic: topic.clone(),
            from,
            limit,
        };
        self.inner.call(author, operation, true).await
    }

    /// Waits for the topic's first event at or after `from`.
    ///
    /// # Errors
    ///
    /// As [`Log::get`].
    pub async fn next(&self, author: &str, topic: &Topic, from: Offset) -> Result<Event> {
        loop {
            let operation = Operation::Next {
                topic: topic.clone(),
                from,
            };
            if let Some(event) = self.inner.call(author, operation, true).await? {
                return Ok(event);
            }
        }
    }
}

impl fmt::Debug for Log {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Log")
            .field("host", &self.inner.host)
            .field("stores", &self.inner.stores.borrow().members)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Asks a store host `operation` on behalf of `author`, and returns its answer, a `T`.
    ///
    /// A store host that cannot be reached is passed over where `repeatable`; otherwise its
    /// failure ends the call, as the store may have done what it was asked.
    async fn call<T: DeserializeOwned>(
        &self,
        author: &str,
        operation: Operation,
        repeatable: bool,
    ) -> Result<T> {
        let request = encode(&Request::Log {
            author: author.to_owned(),
            operation,
        });
        let stores = self.stores.borrow().members.clone();
        let first = self.first().filter(|first| stores.contains(first));
        let order = first
            .iter()
            .chain(stores.iter().filter(|&store| Some(store) != first.as_ref()));
        let mut reason = String::from("no store host is configured");
        for host in order {
            match self.send(host, request.clone()).await {
                Ok(answer) => {
                    self.set_first(Some(host.clone()));
                    let answer = postcard::from_bytes::<Result<T, Failure>>(&answer);
                    return answer.map_err(Error::Wire)?.map_err(Error::from);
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

    /// Sends `request` to the log on `host`: the server on this host directly, any other
    /// through the peers.
    async fn send(&self, host: &str, request: Vec<u8>) -> io::Result<Vec<u8>> {
        let local = self.local.borrow().upgrade();
        if host == self.host
            && let Some(server) = local
        {
            return Ok(server.handle(&self.host, request).await);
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
