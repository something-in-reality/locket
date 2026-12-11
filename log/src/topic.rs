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

    /// Publishes `event` as its key's newest while `when` holds of the key's newest event, and
    /// returns its offset; or the conflict, which names the offset of the key's newest event.
    ///
    /// # Errors
    ///
    /// As [`Log::append`], but a conflict.
    pub async fn set_when(&self, event: &E, when: When) -> Result<Result<Offset, Conflict>>
    where
        E::Key: fmt::Display,
    {
        match self.log.append(vec![Put::set(event).when(when)]).await {
            Ok(appended) => Ok(Ok(appended.start)),
            Err(Error::Conflict { index, newest }) => Ok(Err(Conflict {
                index: u32::try_from(index).unwrap_or(u32::MAX),
                newest,
            })),
            Err(error) => Err(error),
        }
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

    /// Publishes the removal of `key`, and returns its offset.
    ///
    /// # Errors
    ///
    /// As [`Log::append`].
    pub async fn delete(&self, key: &E::Key) -> Result<Offset>
    where
        E::Key: fmt::Display,
    {
        let appended = self.log.append(vec![Put::delete::<E>(key)]).await?;
        Ok(appended.start)
    }

    /// Subscribes to the topic from `start`, as [`Log::subscription`] does; a
    /// [`Table`](schema::log::Table) of `E` folds what it yields.
    #[must_use]
    pub fn subscription(&self, start: Start) -> Subscription {
        self.log.subscription(&E::TOPIC, None, start)
    }

    /// Subscribes to `key` alone of the topic from `start`, as [`Log::subscription`] does.
    #[must_use]
    pub fn key_subscription(&self, key: &E::Key, start: Start) -> Subscription
    where
        E::Key: fmt::Display,
    {
        let key = key.to_string();
        self.log.subscription(&E::TOPIC, Some(&key), start)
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
