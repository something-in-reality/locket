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
/// Each request goes to the store that leads: first the one that last answered, then the store
/// a store names as leader, then each store in the declaration's order. A read is linearizable.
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
    /// The store that last answered as leader, or the one to ask first.
    leader: Mutex<Option<String>>,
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
                leader: Mutex::new(None),
            }),
        }
    }

    /// Appends `puts` as `author`'s, every one or none, at consecutive offsets, and returns
    /// their offsets.
    ///
    /// # Errors
    ///
    /// [`Error::Conflict`] if a put's condition does not hold; [`Error::Refused`] if `author`
    /// does not append to a put's topic; [`Error::Unavailable`] if no store that leads answered,
    /// where the puts may still be appended.
    pub async fn append(&self, author: &str, puts: Vec<Put>) -> Result<Range<Offset>> {
        self.inner
            .call(author, Operation::Append(puts), false)
            .await
    }

    /// Returns the newest event of `key` on `topic`, or `None` where the key holds none.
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
    /// after `after` where given.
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
    /// Asks the store that leads `operation` on behalf of `author`, and returns its answer, a
    /// `T`.
    ///
    /// A store that does not lead names the leader it knows, which is asked next, or else the
    /// next store not asked. A store that cannot be reached is passed over where `repeatable`;
    /// otherwise its failure ends the call, as the store may have done what it was asked.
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
        let untried =
            |tried: &[String]| stores.iter().find(|store| !tried.contains(store)).cloned();
        let mut tried = Vec::new();
        let mut target = self.hint().or_else(|| untried(&tried));
        let mut reason = String::from("no store host is configured");
        while let Some(host) = target.take() {
            tried.push(host.clone());
            let answer = match self.send(&host, request.clone()).await {
                Ok(answer) => answer,
                Err(error) => {
                    reason = format!("failed to reach `{host}`: {error}");
                    self.set_hint(following(&stores, &host));
                    if !repeatable {
                        break;
                    }
                    target = untried(&tried);
                    continue;
                }
            };
            match postcard::from_bytes::<Result<T, Failure>>(&answer).map_err(Error::Wire)? {
                Ok(value) => {
                    self.set_hint(Some(host));
                    return Ok(value);
                }
                Err(Failure::NotLeader(leader)) => {
                    reason = format!("`{host}` does not lead");
                    target = leader
                        .filter(|leader| !tried.contains(leader))
                        .or_else(|| untried(&tried));
                }
                Err(failure) => return Err(failure.into()),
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

    /// Returns the store to ask first.
    fn hint(&self) -> Option<String> {
        self.leader
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Makes `store` the store to ask first.
    fn set_hint(&self, store: Option<String>) {
        *self.leader.lock().unwrap_or_else(PoisonError::into_inner) = store;
    }
}

/// Returns the store after `host` in `stores`, the first after the last.
fn following(stores: &[String], host: &str) -> Option<String> {
    let index = stores.iter().position(|store| store == host)?;
    stores.get((index + 1) % stores.len()).cloned()
}
