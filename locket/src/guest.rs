//! A component's side: the bindings of the interfaces of state and of `locket:proc`, and typed
//! topics over them.
//!
//! [`keyvalue`], [`messaging`], [`blobstore`], [`proc`] and [`component`] are wit-bindgen's
//! bindings of `locket:keyvalue`, `locket:messaging`, `locket:blobstore`, `locket:proc` and
//! `locket:component`. A component's own bindings name them with wit-bindgen's `with`, so its
//! exports `locket:keyvalue/watcher` and `locket:messaging/incoming-handler` take their types.
//! [`wit_stream`] and [`wit_future`] make the streams and futures their functions take, as
//! `locket:blobstore`'s `write-data` takes an object's value.
//!
//! A [`Topic`] is a topic of one [`Event`] type, read and written as a bucket of
//! `locket:keyvalue` by its events' keys, and published to through `locket:messaging` where its
//! events have none. Each event is its postcard.
//!
//! The bindings compile on every target and reach a host only on WebAssembly, so a component's
//! logic and glue are checked and unit-tested natively.

use std::fmt;
use std::marker::PhantomData;
use std::str::FromStr;

use crate::{Error, Event, Result, decode, encode};

#[allow(
    missing_docs,
    missing_debug_implementations,
    reason = "wit-bindgen generates the items and documents what the WIT documents"
)]
mod bindings {
    wit_bindgen::generate!({
        inline: r#"
            package locket:guest;

            world guest {
                import locket:keyvalue/store@0.1.0;
                import locket:keyvalue/atomics@0.1.0;
                import locket:keyvalue/batch@0.1.0;
                import locket:messaging/producer@0.1.0;
                import locket:blobstore/blobstore@0.1.0;
                import locket:proc/proc@1.0.0;
            }
        "#,
        path: [
            "wit/component.wit",
            "wit/proc.wit",
            "wit/keyvalue",
            "wit/messaging",
            "wit/blobstore",
        ],
        generate_all,
    });
}

pub use bindings::locket::{blobstore, component, keyvalue, messaging, proc};
pub use bindings::{wit_future, wit_stream};

use keyvalue::atomics;
use keyvalue::store::{self, Bucket};
use messaging::producer;
use messaging::types::{Client, Message};

/// A topic of the log whose events are `E`'s, opened as a bucket of `locket:keyvalue`.
///
/// The component's grant names the topic and how it uses it; the kernel refuses what it does not
/// grant.
pub struct Topic<E> {
    bucket: Bucket,
    event: PhantomData<fn() -> E>,
}

impl<E: Event> fmt::Debug for Topic<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Topic").field("topic", &E::TOPIC).finish_non_exhaustive()
    }
}

impl<E: Event> Topic<E> {
    /// Opens `E`'s topic.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the component is granted no use of the topic.
    pub async fn open() -> Result<Topic<E>> {
        let bucket = store::open(E::TOPIC.to_owned()).await?;
        Ok(Topic { bucket, event: PhantomData })
    }

    /// Returns the newest event of each key that holds one, page by page of its keys; an event
    /// names its own key.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the component is not granted to read the topic, or an
    /// event is not postcard of an `E`, and [`Error::Retry`] where the log cannot answer now.
    pub async fn values(&self) -> Result<Vec<E>> {
        let (mut values, mut cursor) = (Vec::new(), None);
        loop {
            let page = self.bucket.list_keys(cursor).await?;
            for key in page.keys {
                if let Some(value) = self.bucket.get(key).await? {
                    values.push(decode(&value)?);
                }
            }
            cursor = page.cursor;
            if cursor.is_none() {
                return Ok(values);
            }
        }
    }
}

impl<E> Topic<E>
where
    E: Event,
    E::Key: fmt::Display + FromStr,
{
    /// Returns the newest event of `key`, or `None` where the key holds none.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the component is not granted to read the topic, or the
    /// event is not postcard of an `E`, and [`Error::Retry`] where the log cannot answer now.
    pub async fn get(&self, key: &E::Key) -> Result<Option<E>> {
        let value = self.bucket.get(key.to_string()).await?;
        value.as_deref().map(decode).transpose()
    }

    /// Publishes `event` as its key's newest.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the component is not granted to produce the topic, and
    /// [`Error::Retry`] where the log cannot take it now.
    pub async fn set(&self, event: &E) -> Result<()> {
        Ok(self.bucket.set(event.key().to_string(), encode(event)).await?)
    }

    /// Removes `key`: publishes its removal, where it holds an event.
    ///
    /// # Errors
    ///
    /// As [`set`](Topic::set).
    pub async fn delete(&self, key: &E::Key) -> Result<()> {
        Ok(self.bucket.delete(key.to_string()).await?)
    }

    /// Reads the newest event of `key`, which a [`swap`](Topic::swap) is conditional on.
    ///
    /// # Errors
    ///
    /// As [`get`](Topic::get).
    pub async fn cas(&self, key: &E::Key) -> Result<Cas<E>> {
        Cas::read(atomics::Cas::new(&self.bucket, key.to_string()).await?).await
    }

    /// Publishes `event` as its key's newest, where the key's newest event is still the one
    /// `cas` read.
    ///
    /// Returns `Err` with the key's newest event, read again, where another event has replaced
    /// it.
    ///
    /// # Errors
    ///
    /// As [`set`](Topic::set) and [`get`](Topic::get).
    pub async fn swap(&self, cas: Cas<E>, event: &E) -> Result<Result<(), Cas<E>>> {
        match atomics::swap(cas.cas, encode(event)).await {
            Ok(()) => Ok(Ok(())),
            Err(atomics::CasError::CasFailed(cas)) => Ok(Err(Cas::read(cas).await?)),
            Err(atomics::CasError::StoreError(error)) => Err(error.into()),
        }
    }

    /// Returns a page of the topic's keys that hold an event, from `cursor`, and the cursor of
    /// the next page; `None` after the last.
    ///
    /// # Errors
    ///
    /// As [`get`](Topic::get), and [`Error::Reject`] where a key does not parse as `E`'s.
    pub async fn keys(&self, cursor: Option<String>) -> Result<(Vec<E::Key>, Option<String>)> {
        let page = self.bucket.list_keys(cursor).await?;
        let parse = |key: String| {
            key.parse()
                .map_err(|_| Error::Reject(format!("invalid key `{key}` of `{}`", E::TOPIC)))
        };
        let keys = page.keys.into_iter().map(parse).collect::<Result<_>>()?;
        Ok((keys, page.cursor))
    }
}

impl<E: Event<Key = ()>> Topic<E> {
    /// Publishes `event` on `E`'s topic, whose events have no key.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the component is not granted to produce the topic, and
    /// [`Error::Retry`] where the log cannot take it now.
    pub async fn publish(event: &E) -> Result<()> {
        let client = Client::connect(String::new()).await?;
        Ok(producer::send(&client, E::TOPIC.to_owned(), Message::new(&encode(event))).await?)
    }
}

/// The newest event of a key as read, which a [`swap`](Topic::swap) of the key holds only while
/// it is still the newest.
pub struct Cas<E> {
    cas: atomics::Cas,
    current: Option<E>,
}

impl<E: Event> Cas<E> {
    /// Returns the handle `cas` with the event it reads.
    async fn read(cas: atomics::Cas) -> Result<Cas<E>> {
        let current = cas.current().await?.as_deref().map(decode).transpose()?;
        Ok(Cas { cas, current })
    }

    /// Returns the key's newest event as read; `None` where the key held none.
    pub fn current(&self) -> Option<&E> {
        self.current.as_ref()
    }
}

impl<E: fmt::Debug> fmt::Debug for Cas<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cas").field("current", &self.current).finish_non_exhaustive()
    }
}

impl From<store::Error> for Error {
    fn from(error: store::Error) -> Error {
        match error {
            store::Error::NoSuchStore => Error::Reject("no such topic".into()),
            store::Error::AccessDenied => Error::Reject("topic not granted".into()),
            store::Error::Other(message) => Error::Retry(message),
        }
    }
}

impl From<messaging::types::Error> for Error {
    fn from(error: messaging::types::Error) -> Error {
        use messaging::types::Error as Messaging;
        match error {
            Messaging::Timeout => Error::Retry("timed out".into()),
            Messaging::Connection(message) | Messaging::Other(message) => Error::Retry(message),
            Messaging::PermissionDenied(message) => Error::Reject(message),
        }
    }
}

impl From<Error> for messaging::types::Error {
    /// Returns `error` as a consumer's handler answers it, the inverse of the conversion into
    /// [`Error`]: a refusal as `permission-denied`, anything else as `other`.
    fn from(error: Error) -> messaging::types::Error {
        use messaging::types::Error as Messaging;
        match error {
            Error::Retry(message) => Messaging::Other(message),
            Error::Reject(message) => Messaging::PermissionDenied(message),
        }
    }
}

impl From<component::types::Error> for Error {
    fn from(error: component::types::Error) -> Error {
        match error {
            component::types::Error::Retry(message) => Error::Retry(message),
            component::types::Error::Reject(message) => Error::Reject(message),
        }
    }
}

impl From<Error> for component::types::Error {
    fn from(error: Error) -> component::types::Error {
        match error {
            Error::Retry(message) => component::types::Error::Retry(message),
            Error::Reject(message) => component::types::Error::Reject(message),
        }
    }
}
