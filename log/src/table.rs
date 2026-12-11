//! What reading a topic yields: an [`Item`] of a subscription, a [`Table`] folded from one, and
//! [`Topic`], one of locket's topics read and written as its event's type.

use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;

use futures::{Stream, StreamExt as _};
use serde::de::DeserializeOwned;
use tokio::sync::watch;

use crate::client::Log;
use crate::error::{Error, Result};
use crate::event::{Offset, Put, Record};

/// What a subscription of a topic yields: an event, or that every event the topic held when it
/// was subscribed has been yielded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item<V = Vec<u8>> {
    /// An event of the topic.
    Record(Record<V>),
    /// Every event the topic held is yielded; each after is appended since.
    Live,
}

/// A topic folded to the newest event of each key whose value is postcard of a `V`: a removal,
/// or a value that is no `V`, unbinds its key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table<V> {
    newest: BTreeMap<String, Record<V>>,
    end: Offset,
}

impl<V> Default for Table<V> {
    fn default() -> Self {
        Table {
            newest: BTreeMap::new(),
            end: Offset::default(),
        }
    }
}

impl<V> Table<V> {
    /// Returns the newest event of `key`, where it binds a value.
    pub fn get(&self, key: &str) -> Option<&Record<V>> {
        self.newest.get(key)
    }

    /// Returns each key that binds a value and its newest event, in the keys' order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Record<V>)> {
        self.newest.iter().map(|(key, event)| (key.as_str(), event))
    }

    /// Returns the offset after the last event folded.
    pub fn end(&self) -> Offset {
        self.end
    }
}

impl<V: DeserializeOwned> Table<V> {
    /// Folds `event` in: its value binds its key, or its removal, or a value that is no `V`,
    /// unbinds it.
    pub(crate) fn insert(&mut self, event: Record) {
        self.end = self.end.max(event.offset.next());
        let key = event.key.clone();
        match event.decode::<V>() {
            Ok(event) if event.value.is_some() => {
                self.newest.insert(key, event);
            }
            _ => {
                self.newest.remove(&key);
            }
        }
    }
}

/// `E`'s topic, as one principal reaches it: its events read and written as `E`s.
pub struct Topic<E> {
    log: Log,
    event: PhantomData<fn() -> E>,
}

impl<E> fmt::Debug for Topic<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Topic")
            .field("log", &self.log)
            .finish_non_exhaustive()
    }
}

impl<E> Clone for Topic<E> {
    fn clone(&self) -> Self {
        Topic {
            log: self.log.clone(),
            event: PhantomData,
        }
    }
}

impl<E: schema::Event> Topic<E> {
    /// Returns `E`'s topic, as `log` reaches it.
    pub(crate) fn new(log: Log) -> Topic<E> {
        Topic {
            log,
            event: PhantomData,
        }
    }

    /// Returns the newest event of the empty key, where it holds a value: the newest event of a
    /// topic whose events have no key.
    ///
    /// # Errors
    ///
    /// As [`Log::get`], and [`Error::Decode`] where the value is no `E`.
    pub async fn newest(&self) -> Result<Option<Record<E>>>
    where
        E: schema::Event<Key = ()>,
    {
        self.read("").await
    }

    /// Returns the newest event of `key`, where it holds a value.
    ///
    /// # Errors
    ///
    /// As [`Log::get`], and [`Error::Decode`] where the value is no `E`.
    pub async fn get(&self, key: &E::Key) -> Result<Option<Record<E>>>
    where
        E::Key: fmt::Display,
    {
        self.read(&key.to_string()).await
    }

    /// Publishes `event` as its key's newest, and returns its offset.
    ///
    /// # Errors
    ///
    /// As [`Log::append`].
    pub async fn set(&self, event: &E) -> Result<Offset>
    where
        E::Key: fmt::Display,
    {
        let appended = self.log.append(vec![Put::set(event)]).await?;
        Ok(appended.start)
    }

    /// Publishes `event` on a topic whose events have no key, and returns its offset.
    ///
    /// # Errors
    ///
    /// As [`Log::append`].
    pub async fn publish(&self, event: &E) -> Result<Offset>
    where
        E: schema::Event<Key = ()>,
    {
        let appended = self.log.append(vec![Put::publish(event)]).await?;
        Ok(appended.start)
    }

    /// Returns each event of the topic from `from` as an `E`, as [`Log::subscribe`] does; an
    /// event whose value is no `E` ends it with [`Error::Decode`].
    pub fn subscribe(
        &self,
        from: Offset,
    ) -> impl Stream<Item = Result<Item<E>>> + Send + 'static + use<E>
    where
        E: 'static,
    {
        self.log.subscribe(&E::TOPIC, from).map(|item| match item? {
            Item::Record(event) => Ok(Item::Record(event.decode().map_err(Error::Decode)?)),
            Item::Live => Ok(Item::Live),
        })
    }

    /// Returns the table of the topic, as [`Log::table`] does.
    ///
    /// # Errors
    ///
    /// As [`Log::table`].
    pub async fn table(&self) -> Result<watch::Receiver<Table<E>>>
    where
        E: Send + Sync + 'static,
    {
        self.log.table(&E::TOPIC).await
    }

    /// Returns the newest event of `key`, where it holds a value.
    async fn read(&self, key: &str) -> Result<Option<Record<E>>> {
        let Some(event) = self.log.get(&E::TOPIC, key).await? else {
            return Ok(None);
        };
        let event = event.decode::<E>().map_err(Error::Decode)?;
        Ok(event.value.is_some().then_some(event))
    }
}
