//! [`Topic`], one of locket's topics read and written as its event's type.

use std::fmt;
use std::marker::PhantomData;

use schema::log::{Conflict, Start};

use crate::client::{Log, Subscription};
use crate::error::{Error, Result};
use crate::event::{Offset, Put, Record, When};

/// `E`'s topic, as one principal reaches it: its events read and written as `E`s.
pub struct Topic<E> {
    pub(crate) log: Log,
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
    /// As [`Topic::get`].
    pub async fn newest(&self) -> Result<Option<Record<E>>>
    where
        E: schema::Event<Key = ()>,
    {
        self.read("").await
    }

    /// Returns the newest event of `key`, where it holds a value: a subscription to the key,
    /// read to its first bookmark on the first `log` host that admits it.
    ///
    /// # Errors
    ///
    /// [`Error::PermissionDenied`] if the author does not read the topic; [`Error::Unavailable`]
    /// if no store that leads answered; [`Error::Decode`] where the value is no `E`.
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
        self.put(Put::set(event)).await
    }

    /// Publishes `event` as its key's newest while `when` holds of the key's newest event, and
    /// returns its offset; or the conflict, which names the offset of the key's newest event.
    ///
    /// # Errors
    ///
    /// As [`Log::append`].
    pub async fn set_when(&self, event: &E, when: When) -> Result<Result<Offset, Conflict>>
    where
        E::Key: fmt::Display,
    {
        self.log.append(vec![Put::set(event).when(when)]).await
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
        self.put(Put::publish(event)).await
    }

    /// Publishes the removal of `key`, and returns its offset.
    ///
    /// # Errors
    ///
    /// As [`Log::append`].
    pub async fn delete(&self, key: &E::Key) -> Result<Offset>
    where
        E::Key: fmt::Display,
    {
        self.put(Put::delete::<E>(key)).await
    }

    /// Subscribes to the topic from `start`, as [`Log::subscribe`] does; a
    /// [`Table`](schema::log::Table) of `E` folds what it yields.
    #[must_use]
    pub fn subscribe(&self, start: Start) -> Subscription {
        self.log.subscribe(&E::TOPIC, None, start)
    }

    /// Subscribes to `key` alone of the topic from `start`, as [`Log::subscribe`] does.
    #[must_use]
    pub fn subscribe_key(&self, key: &E::Key, start: Start) -> Subscription
    where
        E::Key: fmt::Display,
    {
        let key = key.to_string();
        self.log.subscribe(&E::TOPIC, Some(&key), start)
    }

    /// Appends `put`, which states no condition, and returns its offset.
    async fn put(&self, put: Put) -> Result<Offset> {
        let appended = self.log.append(vec![put]).await?;
        appended.map_err(|_| Error::Rejected(String::from("an unconditional append conflicted")))
    }

    /// Returns the newest event of `key`, where it holds a value.
    async fn read(&self, key: &str) -> Result<Option<Record<E>>> {
        let Some(event) = self.log.newest(&E::TOPIC, key).await? else {
            return Ok(None);
        };
        let event = event.decode::<E>().map_err(Error::Decode)?;
        Ok(event.value.is_some().then_some(event))
    }
}
