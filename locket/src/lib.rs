//! What a locket component is written against.
//!
//! A component is its world: the interfaces it imports and exports, typed WIT in WASI 0.3's
//! idiom. Locket's own packages are under `wit/`: `locket:component` (the `error` every request
//! may answer), `locket:proc`, the providers' `locket:machine`, `locket:dns` and `locket:bucket`,
//! `locket:deploy`, and the interfaces of state, `locket:keyvalue` and `locket:blobstore`, which
//! `log` and `object` serve. What a component signs, logs or sends is [`schema`]'s, which this
//! crate re-exports.
//!
//! [`keyvalue`], [`blobstore`], [`proc`], [`component`] and [`config`] are wit-bindgen's bindings
//! of `locket:keyvalue`, `locket:blobstore`, `locket:proc`, `locket:component` and `wasi:config`.
//! A component's own bindings name them with wit-bindgen's `with`, so its export
//! `locket:keyvalue/watcher` takes their types.
//!
//! [`setting`] reads a setting of `wasi:config`, parsed. [`declaration`] reads the newest
//! declaration and [`open`] one handed to the component, each believed only where the locket's
//! key, the setting [`LOCKET_ID`](schema::setting::LOCKET_ID), signed it.
//!
//! A [`Topic`] is a topic of one [`Event`] type, read and written as a bucket of
//! `locket:keyvalue` by its events' keys; a topic whose events have none holds its newest as the
//! empty key's. Each event is its postcard.
//!
//! A [`Container`] is a container of `locket:blobstore`: objects by name, each written through a
//! [`Writer`] and read through a [`Reader`], a stream of chunks and the end it comes to.
//!
//! A [`Process`] is a program of the host started through `locket:proc`.
//!
//! [`retry`] runs a round of a component's work again after each failure that may pass, with
//! `backon`'s exponential backoff on `wasi:clocks` ([`sleep`]).
//!
//! With the feature `sockets`, [`tcp`] is TCP through `wasi:sockets`: a listener, and a
//! connection as tokio's `AsyncRead` and `AsyncWrite`. With the feature `http`, [`http`] sends
//! requests through `wasi:http/client`. With the feature `filesystem`, [`filesystem`] reaches the
//! directories the component is granted.
//!
//! The bindings compile on every target and reach a host only on WebAssembly, so a component's
//! logic and glue are checked and unit-tested natively.

use std::fmt;
use std::marker::PhantomData;
use std::ops::RangeInclusive;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use backon::{ExponentialBuilder, Retryable as _};

use wit_bindgen::{
    FutureReader, FutureWriter, JoinHandle, StreamReader, StreamResult, StreamWriter,
};

pub use schema;
use schema::declaration::{Declaration, Signed};
use schema::identity::{Id, Locket};
use schema::nix::Exited;
use schema::{Error, Event, Result, decode, encode};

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
                import locket:log/log@1.0.0;
                import locket:keyvalue/store@0.1.0;
                import locket:keyvalue/atomics@0.1.0;
                import locket:keyvalue/batch@0.1.0;
                import locket:blobstore/blobstore@0.1.0;
                import locket:proc/proc@1.0.0;
                import locket:identity/identity@1.0.0;
                import wasi:config/store@0.2.0-rc.1;
            }
        "#,
        path: [
            "wit/component.wit",
            "wit/deps/clocks.wit",
            "wit/log.wit",
            "wit/proc.wit",
            "wit/identity.wit",
            "wit/keyvalue",
            "wit/blobstore",
            "wit/deps/config",
        ],
        with: { "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock },
        generate_all,
    });
}

pub use bindings::locket::{blobstore, component, identity, keyvalue, log, proc};
pub use bindings::wasi::config;

#[cfg(feature = "filesystem")]
pub mod filesystem;
#[cfg(feature = "http")]
pub mod http;
#[cfg(feature = "sockets")]
pub mod tcp;
pub mod topic;

use bindings::{wit_future, wit_stream};
use blobstore::blobstore::get_container;
use keyvalue::store::{self, Bucket};
use keyvalue::{atomics, batch};

/// The wait after a first failure of [`retry`]'s round; it doubles with each failure after, up
/// to [`LONGEST`].
const FIRST: Duration = Duration::from_secs(1);

/// The longest wait after a failure of [`retry`]'s round.
const LONGEST: Duration = Duration::from_secs(5 * 60);

/// Runs `round` until it succeeds or fails for good. A failure `transient` holds is written to
/// standard error after `what`, and the round runs again after a wait from a second, doubled
/// with each failure, up to five minutes, without end.
///
/// # Errors
///
/// Returns the first failure of `round` that `transient` does not hold.
pub async fn retry<T, E, F, Fut>(
    what: &str,
    transient: impl FnMut(&E) -> bool,
    round: F,
) -> std::result::Result<T, E>
where
    E: std::error::Error + 'static,
    F: FnMut() -> Fut,
    Fut: Future<Output = std::result::Result<T, E>>,
{
    let backoff = ExponentialBuilder::new()
        .with_min_delay(FIRST)
        .with_max_delay(LONGEST)
        .without_max_times();
    round
        .retry(backoff)
        .sleep(sleep)
        .when(transient)
        .notify(|error, wait| {
            eprintln!(
                "{what} failed: {}; again in {wait:?}",
                schema::Report::new(error)
            );
        })
        .await
}

/// Waits `duration` on `wasi:clocks`.
pub async fn sleep(duration: Duration) {
    let nanoseconds = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
    wasip3::clocks::monotonic_clock::wait_for(nanoseconds).await;
}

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

/// Returns the locket's id: the setting [`LOCKET_ID`](schema::setting::LOCKET_ID).
///
/// # Errors
///
/// As [`setting`].
fn locket() -> Result<Id<Locket>> {
    setting(schema::setting::LOCKET_ID)
}

/// Returns the newest declaration on `locket:declaration@2`, where the locket's key signed it:
/// the key whose id is the setting [`LOCKET_ID`](schema::setting::LOCKET_ID). `None` where none
/// is published, or the locket's key did not sign the newest.
///
/// # Errors
///
/// As [`setting`], and as [`Topic::newest`].
pub async fn declaration() -> Result<Option<Declaration>> {
    let locket = locket()?;
    let signed = Topic::<Signed>::open().await?.newest().await?;
    Ok(signed.and_then(|signed| signed.open(&locket).ok()))
}

/// Returns the declaration `signed` holds, where the locket's key signed it: the key whose id is
/// the setting [`LOCKET_ID`](schema::setting::LOCKET_ID).
///
/// # Errors
///
/// Returns [`Error::Reject`] where the locket's key did not sign it, as [`Signed::open`], and as
/// [`setting`].
pub fn open(signed: &Signed) -> Result<Declaration> {
    Ok(signed.open(&locket()?)?)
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

    /// Returns the newest event of each key that holds one, each page of its keys read in one
    /// `get-many`; an event names its own key.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the component is not granted to read the topic, or an
    /// event is not postcard of an `E`, and [`Error::Retry`] where the log cannot answer now.
    pub async fn values(&self) -> Result<Vec<E>> {
        let (mut values, mut cursor) = (Vec::new(), None);
        loop {
            let page = self.bucket.list_keys(cursor).await?;
            let read = batch::get_many(&self.bucket, page.keys).await?;
            for value in read.into_iter().filter_map(|(_, value)| value) {
                values.push(decode(&value)?);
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
        Ok(value.as_deref().map(decode).transpose()?)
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
    /// Returns the topic's newest event, which its bucket holds as the value of the empty key;
    /// `None` where it holds none.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the component is not granted to read the topic, or the
    /// event is not postcard of an `E`, and [`Error::Retry`] where the log cannot answer now.
    pub async fn newest(&self) -> Result<Option<E>> {
        let value = self.bucket.get(String::new()).await?;
        Ok(value.as_deref().map(decode).transpose()?)
    }
}

/// The most lines of standard error an [`Exited`] carries.
const STDERR_LINES: usize = 20;

impl proc::proc::Command {
    /// Returns the command that runs `program` with `arguments`, in the kernel's directory and
    /// environment.
    pub fn new(program: impl Into<String>, arguments: impl IntoIterator<Item = String>) -> Self {
        proc::proc::Command {
            program: program.into(),
            arguments: arguments.into_iter().collect(),
            environment: Vec::new(),
            directory: None,
        }
    }
}

/// A program of the host, started through `locket:proc`: its standard output, its standard
/// error, and the status it exits with, which is 128 and the signal's number where a signal
/// ended it.
pub struct Process {
    /// The program.
    pub program: String,
    /// Its standard output.
    pub stdout: StreamReader<u8>,
    /// Its standard error.
    pub stderr: StreamReader<u8>,
    /// Its exit status, once it exits.
    pub status: FutureReader<i32>,
}

impl fmt::Debug for Process {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Process")
            .field("program", &self.program)
            .finish_non_exhaustive()
    }
}

impl Process {
    /// Starts `command`, its standard input closed.
    ///
    /// # Errors
    ///
    /// As [`Process::fed`].
    pub async fn start(command: proc::proc::Command) -> Result<Process> {
        let (input, stdin) = wit_stream::new::<u8>();
        drop(input);
        Process::fed(command, stdin).await
    }

    /// Starts `command`, its standard input `stdin`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the component's grant does not name the program, and
    /// [`Error::Retry`] where it does not start now.
    pub async fn fed(command: proc::proc::Command, stdin: StreamReader<u8>) -> Result<Process> {
        let program = command.program.clone();
        let (stdout, stderr, status) = proc::proc::run(command, stdin).await?;
        Ok(Process {
            program,
            stdout,
            stderr,
            status,
        })
    }

    /// Waits for it to exit, and returns its standard output.
    ///
    /// # Errors
    ///
    /// Returns [`Exited`], with the last lines of its standard error, where it exits with a
    /// status other than 0.
    pub async fn output(self) -> std::result::Result<Vec<u8>, Exited> {
        let Process {
            program,
            stdout,
            stderr,
            status,
        } = self;
        let stderr: JoinHandle<Vec<u8>> = wit_bindgen::spawn_local(stderr.collect());
        let stdout = stdout.collect().await;
        let stderr = stderr.await.unwrap_or_default();
        let status = status.await;
        if status == 0 {
            return Ok(stdout);
        }
        let stderr = String::from_utf8_lossy(&stderr);
        let lines: Vec<&str> = stderr.lines().collect();
        let output = lines[lines.len().saturating_sub(STDERR_LINES)..].join("\n");
        Err(Exited {
            program,
            status,
            output,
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
/// does not grant. A container not granted, or an object it does not hold, is answered
/// [`Error::Reject`]; any other failure of the draft, which it leaves as text, [`Error::Retry`].
pub struct Container {
    name: schema::TopicName,
    container: Arc<blobstore::container::Container>,
}

impl fmt::Debug for Container {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Container")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// A failure of a WASI draft `log` and `object` serve.
enum Drafted {
    /// `locket:keyvalue`'s error.
    Keyvalue(store::Error),
    /// `locket:blobstore`'s text, and whether what it named does not exist: a container not
    /// granted, or an object the container does not hold.
    Blobstore {
        /// The text.
        error: String,
        /// Whether what it named does not exist.
        missing: bool,
    },
}

/// Returns a failure of `locket:keyvalue` or `locket:blobstore` as a request's error: a refusal
/// the draft names (access denied, no such store, a container or object that does not exist) is
/// [`Error::Reject`]; any other failure, which the draft leaves as text, is [`Error::Retry`].
fn drafted(failure: Drafted) -> Error {
    match failure {
        Drafted::Keyvalue(store::Error::NoSuchStore) => Error::Reject("no such topic".into()),
        Drafted::Keyvalue(store::Error::AccessDenied) => Error::Reject("topic not granted".into()),
        Drafted::Keyvalue(store::Error::Other(message)) => Error::Retry(message),
        Drafted::Blobstore {
            error,
            missing: true,
        } => Error::Reject(error),
        Drafted::Blobstore {
            error,
            missing: false,
        } => Error::Retry(error),
    }
}

/// Returns a failure of `locket:blobstore` that names nothing missing.
fn unnamed(error: String) -> Error {
    drafted(Drafted::Blobstore {
        error,
        missing: false,
    })
}

impl Container {
    /// Opens the container `name`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the component is granted no use of the container: the
    /// one error `get-container` answers.
    pub async fn open(name: &schema::TopicName) -> Result<Container> {
        let container = get_container(name.to_string()).await.map_err(|error| {
            drafted(Drafted::Blobstore {
                error,
                missing: true,
            })
        })?;
        Ok(Container {
            name: name.clone(),
            container: Arc::new(container),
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
    /// Returns [`Error::Reject`] where the container holds no such object, and [`Error::Retry`]
    /// where it cannot be read now.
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
        let (stream, end) = match read {
            Ok(read) => read,
            Err(error) => return Err(self.failed(object, error).await),
        };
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
            .map_err(unnamed)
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
            .map_err(unnamed)
    }

    /// Returns the size of the object `object`, in bytes.
    ///
    /// # Errors
    ///
    /// As [`read`](Container::read).
    pub async fn size(&self, object: &str) -> Result<u64> {
        match self.container.object_info(object.to_owned()).await {
            Ok(info) => Ok(info.size),
            Err(error) => Err(self.failed(object, error).await),
        }
    }

    /// Returns the failure `error` of an operation on the object `object`, as [`drafted`]
    /// classifies it once the container is asked whether it holds the object.
    async fn failed(&self, object: &str, error: String) -> Error {
        let held = self.container.has_object(object.to_owned()).await;
        drafted(Drafted::Blobstore {
            error,
            missing: matches!(held, Ok(false)),
        })
    }

    /// Returns the names of the container's objects.
    ///
    /// # Errors
    ///
    /// As [`contains`](Container::contains), and where the names end incomplete.
    pub async fn names(&self) -> Result<Vec<String>> {
        let (names, end) = self.container.list_objects().await.map_err(unnamed)?;
        let names = names.collect().await;
        end.await.map_err(unnamed)?;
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
        Err(unnamed(refused.unwrap_or_else(|| {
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
        written.map_err(unnamed)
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
        self.end.await.map_err(unnamed)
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
    /// Returns `error` as [`drafted`] classifies it.
    fn from(error: store::Error) -> Error {
        drafted(Drafted::Keyvalue(error))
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
    use std::path::Path;

    use wit_parser::{InterfaceId, Resolve, Type, TypeDefKind, TypeId, UnresolvedPackageGroup};

    /// Returns the WIT under `wit/`: each package, and WASI's under `wit/deps/`, resolved.
    fn resolved() -> Resolve {
        let wit = Path::new(env!("CARGO_MANIFEST_DIR")).join("wit");
        let mut groups = Vec::new();
        for directory in [wit.clone(), wit.join("deps")] {
            for entry in std::fs::read_dir(directory)
                .expect("the WIT reads")
                .flatten()
            {
                let path = entry.path();
                if path.is_dir() && entry.file_name() != "deps" {
                    groups.push(UnresolvedPackageGroup::parse_dir(&path).expect("a package"));
                } else if path.is_file() {
                    let text = std::fs::read_to_string(&path).expect("a file of WIT");
                    let group = UnresolvedPackageGroup::parse(&path, &text);
                    groups.push(group.map_err(|(_, error)| error).expect("a package"));
                }
            }
        }
        let main = groups.pop().expect("a package");
        let mut resolve = Resolve::default();
        resolve.push_groups(main, groups).expect("the WIT resolves");
        resolve
    }

    /// Returns each interface of a package of locket's, as `resolve` holds them.
    fn interfaces(resolve: &Resolve) -> impl Iterator<Item = InterfaceId> {
        let packages = resolve.packages.iter().map(|(_, package)| package);
        let locket = packages.filter(|package| package.name.namespace == "locket");
        locket.flat_map(|package| package.interfaces.values().copied())
    }

    /// Returns the type `id` names, through each `use` of it.
    fn defined(resolve: &Resolve, mut id: TypeId) -> TypeId {
        while let TypeDefKind::Type(Type::Id(used)) = resolve.types[id].kind {
            id = used;
        }
        id
    }

    /// The packages of locket's that write a WASI draft, which the kernel serves a component as it
    /// serves `wasi:filesystem`, with the draft's resources and errors.
    const DRAFTS: [&str; 2] = ["keyvalue", "blobstore"];

    /// Returns each interface of a package of locket's that is no WASI draft: an interface one
    /// component exports to another.
    fn between_components(resolve: &Resolve) -> impl Iterator<Item = InterfaceId> {
        interfaces(resolve).filter(|interface| {
            let package = resolve.interfaces[*interface].package;
            let package = package.map(|package| resolve.packages[package].name.name.as_str());
            !package.is_some_and(|package| DRAFTS.contains(&package))
        })
    }

    #[test]
    fn every_interface_between_components_returns_a_component_error() {
        let resolve = &resolved();
        let types = interfaces(resolve).find(|interface| {
            resolve.id_of(*interface).as_deref() == Some("locket:component/types@1.0.0")
        });
        let error = resolve.interfaces[types.expect("locket:component/types")].types["error"];
        let returns_error = |result: Option<Type>| {
            let Some(Type::Id(result)) = result else {
                return false;
            };
            let TypeDefKind::Result(result) = &resolve.types[result].kind else {
                return false;
            };
            matches!(result.err, Some(Type::Id(err)) if defined(resolve, err) == error)
        };
        let mut others = Vec::new();
        for interface in between_components(resolve) {
            for function in resolve.interfaces[interface].functions.values() {
                if !returns_error(function.result) {
                    others.push((resolve.id_of(interface), function.name.clone()));
                }
            }
        }
        assert_eq!(others, []);
    }

    #[test]
    fn no_interface_between_components_passes_a_resource() {
        let resolve = &resolved();
        let mut resources = Vec::new();
        for interface in between_components(resolve) {
            for (name, id) in &resolve.interfaces[interface].types {
                if matches!(
                    resolve.types[defined(resolve, *id)].kind,
                    TypeDefKind::Resource
                ) {
                    resources.push((resolve.id_of(interface), name.clone()));
                }
            }
        }
        assert_eq!(resources, []);
    }

    #[test]
    fn every_handle_is_send_so_a_routers_handler_holds_it_across_an_await() {
        use super::{Cas, Container, Process, Reader, Topic, Writer};
        use schema::declaration::Signed;

        fn send<T: Send>() {}
        send::<Topic<Signed>>();
        send::<Cas<Signed>>();
        send::<Container>();
        send::<Writer>();
        send::<Reader>();
        send::<Process>();
    }

    #[test]
    fn a_drafts_refusal_is_reject_and_any_other_failure_retry() {
        use super::{Drafted, Error, drafted, store};

        let blobstore = |missing| Drafted::Blobstore {
            error: "failed".to_owned(),
            missing,
        };
        let classed = [
            drafted(Drafted::Keyvalue(store::Error::NoSuchStore)),
            drafted(Drafted::Keyvalue(store::Error::AccessDenied)),
            drafted(blobstore(true)),
            drafted(Drafted::Keyvalue(store::Error::Other("failed".to_owned()))),
            drafted(blobstore(false)),
        ];
        let transient = classed.map(|error| matches!(error, Error::Retry(_)));
        assert_eq!(transient, [false, false, false, true, true]);
    }
}
