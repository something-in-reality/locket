//! A component's side: the bindings of the interfaces of state, of `locket:proc` and of
//! `wasi:config`, typed topics over them, and the settings and declaration a component reads.
//!
//! [`keyvalue`], [`messaging`], [`blobstore`], [`proc`], [`component`] and [`config`] are
//! wit-bindgen's bindings of `locket:keyvalue`, `locket:messaging`, `locket:blobstore`,
//! `locket:proc`, `locket:component` and `wasi:config`. A component's own bindings name them with
//! wit-bindgen's `with`, so its exports `locket:keyvalue/watcher` and
//! `locket:messaging/incoming-handler` take their types.
//!
//! [`setting`] reads a setting of `wasi:config`, parsed. [`declaration`] reads the newest
//! declaration and [`open`] one handed to the component, each believed only where the locket's
//! key, the setting [`LOCKET_ID`](crate::setting::LOCKET_ID), signed it.
//!
//! A [`Topic`] is a topic of one [`Event`] type, read and written as a bucket of
//! `locket:keyvalue` by its events' keys, and published to through `locket:messaging` where its
//! events have none. Each event is its postcard.
//!
//! A [`Container`] is a container of `locket:blobstore`: objects by name, each written through a
//! [`Writer`] and read through a [`Reader`], a stream of chunks and the end it comes to.
//!
//! A [`Process`] is a program of the host started through `locket:proc`.
//!
//! With the feature `sockets`, [`tcp`] is TCP through `wasi:sockets`: a listener, and a
//! connection as tokio's `AsyncRead` and `AsyncWrite`. With the feature `http`, [`http`] sends
//! requests through `wasi:http/client`, and [`principal`] reads who made a request the component
//! handles. With the feature `filesystem`, [`filesystem`] reaches the directories the component
//! is granted.
//!
//! The bindings compile on every target and reach a host only on WebAssembly, so a component's
//! logic and glue are checked and unit-tested natively.

use std::fmt;
use std::marker::PhantomData;
use std::ops::RangeInclusive;
use std::rc::Rc;
use std::str::FromStr;

use wit_bindgen::{
    FutureReader, FutureWriter, JoinHandle, StreamReader, StreamResult, StreamWriter,
};

use crate::declaration::{Declaration, Signed};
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
                import wasi:config/store@0.2.0-rc.1;
            }
        "#,
        path: [
            "wit/component.wit",
            "wit/proc.wit",
            "wit/keyvalue",
            "wit/messaging",
            "wit/blobstore",
            "wit/deps/config",
        ],
        generate_all,
    });
}

pub use bindings::locket::{blobstore, component, keyvalue, messaging, proc};
pub use bindings::wasi::config;

#[cfg(feature = "filesystem")]
pub mod filesystem;
#[cfg(feature = "http")]
pub mod http;
#[cfg(feature = "sockets")]
pub mod tcp;

use bindings::{wit_future, wit_stream};
use blobstore::blobstore::get_container;
use keyvalue::atomics;
use keyvalue::store::{self, Bucket};
use messaging::producer;
use messaging::types::{Client, Message};

/// Returns the setting `name`, parsed.
///
/// # Errors
///
/// Returns [`Error::Reject`] where the component has no such setting or it does not parse as a
/// `T`, and [`Error::Retry`] where `wasi:config` cannot answer now.
pub fn setting<T>(name: &str) -> Result<T>
where
    T: FromStr,
    T::Err: fmt::Display,
{
    optional_setting(name)?.ok_or_else(|| Error::Reject(format!("no setting `{name}`")))
}

/// Returns the setting `name`, parsed; `None` where the component has no such setting.
///
/// # Errors
///
/// Returns [`Error::Reject`] where the setting does not parse as a `T`, and [`Error::Retry`]
/// where `wasi:config` cannot answer now.
pub fn optional_setting<T>(name: &str) -> Result<Option<T>>
where
    T: FromStr,
    T::Err: fmt::Display,
{
    let value = config::store::get(name)?;
    let parse = |value: String| {
        value
            .parse()
            .map_err(|error| Error::Reject(format!("invalid setting `{name}`: {error}")))
    };
    value.map(parse).transpose()
}

/// Returns the newest declaration on `locket:declaration@1`, where the locket's key signed it:
/// the key whose id is the setting [`LOCKET_ID`](crate::setting::LOCKET_ID). `None` where none
/// is published, or the locket's key did not sign the newest.
///
/// # Errors
///
/// As [`setting`], and as [`Topic::newest`].
pub async fn declaration() -> Result<Option<Declaration>> {
    let locket = setting(crate::setting::LOCKET_ID)?;
    let signed = Topic::<Signed>::open().await?.newest().await?;
    Ok(signed.and_then(|signed| signed.open(&locket).ok()))
}

/// Returns the declaration `signed` holds, where the locket's key signed it: the key whose id is
/// the setting [`LOCKET_ID`](crate::setting::LOCKET_ID).
///
/// # Errors
///
/// Returns [`Error::Reject`] where the locket's key did not sign it, as
/// [`Signed::open`](crate::declaration::Signed::open), and as [`setting`].
pub fn open(signed: &Signed) -> Result<Declaration> {
    signed.open(&setting(crate::setting::LOCKET_ID)?)
}

/// Returns the principal the kernel names for a request in its `headers`, as the header
/// [`PRINCIPAL`](crate::PRINCIPAL); anonymous where they name none.
#[cfg(feature = "http")]
pub fn principal(headers: &::http::HeaderMap) -> crate::Principal {
    headers
        .get(crate::PRINCIPAL)
        .and_then(|value| value.to_str().ok()?.parse().ok())
        .unwrap_or(crate::Principal::Anonymous)
}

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
        f.debug_struct("Topic")
            .field("topic", &E::TOPIC)
            .finish_non_exhaustive()
    }
}

impl<E: Event> Topic<E> {
    /// Opens `E`'s topic.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the component is granted no use of the topic.
    pub async fn open() -> Result<Topic<E>> {
        let bucket = store::open(E::TOPIC.to_string()).await?;
        Ok(Topic {
            bucket,
            event: PhantomData,
        })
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
        Ok(self
            .bucket
            .set(event.key().to_string(), encode(event))
            .await?)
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
        Ok(producer::send(&client, E::TOPIC.to_string(), Message::new(&encode(event))).await?)
    }

    /// Returns the topic's newest event, which its bucket holds as the value of the empty key;
    /// `None` where it holds none.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the component is not granted to read the topic, or the
    /// event is not postcard of an `E`, and [`Error::Retry`] where the log cannot answer now.
    pub async fn newest(&self) -> Result<Option<E>> {
        let value = self.bucket.get(String::new()).await?;
        value.as_deref().map(decode).transpose()
    }
}

/// A program of the host, started through `locket:proc` with no input: its standard output, its
/// standard error, and the status it exits with, which is 128 and the signal's number where a
/// signal ended it.
pub struct Process {
    /// Its standard output.
    pub stdout: StreamReader<u8>,
    /// Its standard error.
    pub stderr: StreamReader<u8>,
    /// Its exit status, once it exits.
    pub status: FutureReader<i32>,
}

impl fmt::Debug for Process {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Process").finish_non_exhaustive()
    }
}

impl Process {
    /// Starts `command`, its standard input closed.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the component's grant does not name the program, and
    /// [`Error::Retry`] where it does not start now.
    pub async fn start(command: proc::proc::Command) -> Result<Process> {
        let (input, stdin) = wit_stream::new::<u8>();
        drop(input);
        let (stdout, stderr, status) = proc::proc::run(command, stdin).await?;
        Ok(Process {
            stdout,
            stderr,
            status,
        })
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
        f.debug_struct("Cas")
            .field("current", &self.current)
            .finish_non_exhaustive()
    }
}

/// The bytes a [`Reader`] asks for at a time.
const CHUNK: usize = 64 * 1024;

/// An object's end as `locket:blobstore` carries it: `ok`, or why the object is incomplete.
type End = std::result::Result<(), String>;

/// A container of `locket:blobstore`: its objects, by name.
///
/// The component's grant names the container and whether it writes; the kernel refuses what it
/// does not grant. A blobstore error is the draft's string: a container the grant does not name
/// is answered [`Error::Reject`] as it is opened, and any error after [`Error::Retry`].
pub struct Container {
    name: crate::Topic,
    container: Rc<blobstore::container::Container>,
}

impl fmt::Debug for Container {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Container")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Returns the blobstore error `error`, the draft's string, as a request that may be sent again.
fn retry(error: String) -> Error {
    Error::Retry(error)
}

impl Container {
    /// Opens the container `name`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the component is granted no use of the container: the
    /// one error `get-container` answers.
    pub async fn open(name: &crate::Topic) -> Result<Container> {
        let container = get_container(name.to_string())
            .await
            .map_err(Error::Reject)?;
        Ok(Container {
            name: name.clone(),
            container: Rc::new(container),
        })
    }

    /// Writes `content` as the object `object`, replacing any it holds.
    ///
    /// # Errors
    ///
    /// As [`Writer::finish`].
    pub async fn write(&self, object: &str, content: Vec<u8>) -> Result<()> {
        let mut writer = self.writer(object);
        writer.write(content).await?;
        writer.finish().await
    }

    /// Returns the writer of the object `object`, which replaces any it holds once the writer
    /// finishes. A writer dropped unfinished leaves the object as it was.
    pub fn writer(&self, object: &str) -> Writer {
        let (stream, content) = wit_stream::new::<u8>();
        let (end, ended) = wit_future::new::<End>(unfinished);
        let (container, object) = (self.container.clone(), object.to_owned());
        let written = wit_bindgen::spawn_local(async move {
            container.write_data(object, (content, ended)).await
        });
        Writer {
            stream,
            end,
            written,
        }
    }

    /// Returns the reader of the object `object`, whole.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the container holds no such object or it cannot be read
    /// now.
    pub async fn read(&self, object: &str) -> Result<Reader> {
        self.read_range(object, 0..=u64::MAX).await
    }

    /// Returns the reader of the bytes `range` of the object `object`, to its end where `range`
    /// passes it.
    ///
    /// # Errors
    ///
    /// As [`read`](Container::read).
    pub async fn read_range(&self, object: &str, range: RangeInclusive<u64>) -> Result<Reader> {
        let (start, end) = range.into_inner();
        let read = self.container.get_data(object.to_owned(), start, end).await;
        let (stream, end) = read.map_err(retry)?;
        Ok(Reader { stream, end })
    }

    /// Removes the object `object`, where the container holds it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the removal cannot be published now.
    pub async fn delete(&self, object: &str) -> Result<()> {
        self.container
            .delete_object(object.to_owned())
            .await
            .map_err(retry)
    }

    /// Returns whether the container holds the object `object`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the container cannot be read now.
    pub async fn contains(&self, object: &str) -> Result<bool> {
        self.container
            .has_object(object.to_owned())
            .await
            .map_err(retry)
    }

    /// Returns the names of the container's objects.
    ///
    /// # Errors
    ///
    /// As [`contains`](Container::contains), and where the names end incomplete.
    pub async fn names(&self) -> Result<Vec<String>> {
        let (names, end) = self.container.list_objects().await.map_err(retry)?;
        let names = names.collect().await;
        end.await.map_err(retry)?;
        Ok(names)
    }
}

/// Returns the end of an object whose writer was dropped unfinished.
fn unfinished() -> End {
    Err("the object's writer was dropped unfinished".to_owned())
}

/// The writer of one object: its content, chunk by chunk, then its end.
pub struct Writer {
    stream: StreamWriter<u8>,
    end: FutureWriter<End>,
    written: JoinHandle<End>,
}

impl fmt::Debug for Writer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Writer").finish_non_exhaustive()
    }
}

impl Writer {
    /// Writes `chunk`, once the container has taken it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the container took no more: why the write failed.
    pub async fn write(&mut self, chunk: Vec<u8>) -> Result<()> {
        if self.stream.write_all(chunk).await.is_empty() {
            return Ok(());
        }
        let refused = (&mut self.written).await.and_then(std::result::Result::err);
        Err(retry(refused.unwrap_or_else(|| {
            "the object was not taken whole".to_owned()
        })))
    }

    /// Ends the object whole, and returns once the container holds it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the container did not store it: the component is not
    /// granted to write the container, or the write cannot be published now.
    pub async fn finish(self) -> Result<()> {
        let Writer {
            stream,
            end,
            written,
        } = self;
        drop(stream);
        drop(end.write(Ok(())).await);
        let written = written
            .await
            .unwrap_or_else(|| Err("the write was cancelled".to_owned()));
        written.map_err(retry)
    }
}

/// The reader of one object: its content, chunk by chunk, then the end it came to.
pub struct Reader {
    stream: StreamReader<u8>,
    end: FutureReader<End>,
}

impl fmt::Debug for Reader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reader").finish_non_exhaustive()
    }
}

impl Reader {
    /// Returns the next chunk of the object; `None` once its stream has ended, which
    /// [`finish`](Reader::finish) tells whole or not.
    pub async fn read(&mut self) -> Option<Vec<u8>> {
        loop {
            let (result, chunk) = self.stream.read(Vec::with_capacity(CHUNK)).await;
            if !chunk.is_empty() {
                return Some(chunk);
            }
            if matches!(result, StreamResult::Dropped | StreamResult::Cancelled) {
                return None;
            }
        }
    }

    /// Returns how the object ended.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where it ended incomplete.
    pub async fn finish(self) -> Result<()> {
        drop(self.stream);
        self.end.await.map_err(retry)
    }

    /// Returns the object's stream and the future of its end, to hand to another interface that
    /// takes a stream, as a `wasi:http` response's body.
    pub fn into_parts(
        self,
    ) -> (
        StreamReader<u8>,
        FutureReader<std::result::Result<(), String>>,
    ) {
        (self.stream, self.end)
    }
}

impl From<config::store::Error> for Error {
    /// Returns a failure of `wasi:config` as a request that may be sent again.
    fn from(error: config::store::Error) -> Error {
        match error {
            config::store::Error::Upstream(message) | config::store::Error::Io(message) => {
                Error::Retry(message)
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "http")]
    #[test]
    fn the_principal_is_the_header_the_kernel_sets_and_anonymous_without_it() {
        use ::http::{HeaderMap, HeaderValue};

        use crate::Principal;

        let mut headers = HeaderMap::new();
        assert_eq!(principal(&headers), Principal::Anonymous);
        let person = HeaderValue::from_static("person:alice@example.org");
        headers.insert(crate::PRINCIPAL, person);
        assert_eq!(
            principal(&headers),
            Principal::Person("alice@example.org".into())
        );
        headers.insert(crate::PRINCIPAL, HeaderValue::from_static("operator"));
        assert_eq!(principal(&headers), Principal::Anonymous);
    }

    #[test]
    fn a_failure_of_wasi_config_may_pass() {
        let failed = config::store::Error::Io("unreadable".into());
        assert_eq!(Error::from(failed), Error::Retry("unreadable".into()));
    }
}
