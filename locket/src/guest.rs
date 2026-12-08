//! A component's side: the bindings of the interfaces of state and of `locket:proc`, and typed
//! topics over them.
//!
//! [`keyvalue`], [`messaging`], [`blobstore`], [`proc`] and [`component`] are wit-bindgen's
//! bindings of `locket:keyvalue`, `locket:messaging`, `locket:blobstore`, `locket:proc` and
//! `locket:component`. A component's own bindings name them with wit-bindgen's `with`, so its
//! exports `locket:keyvalue/watcher` and `locket:messaging/incoming-handler` take their types.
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
//! connection as tokio's `AsyncRead` and `AsyncWrite`.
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

#[cfg(feature = "sockets")]
pub mod tcp;

use bindings::{wit_future, wit_stream};
use blobstore::blobstore::get_container;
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
/// does not grant. A blobstore error is the draft's string, and each is answered
/// [`Error::Retry`].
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
    /// Returns [`Error::Retry`] where the component is granted no use of the container.
    pub async fn open(name: &crate::Topic) -> Result<Container> {
        let container = get_container(name.to_string()).await.map_err(retry)?;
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
