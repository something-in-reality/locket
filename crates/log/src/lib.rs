//! The log of a locket in a bucket, a directory or memory.
//!
//! The log host opens the [`Store`], and [`Store::log`] returns the [`Log`] of an author. Its futures
//! complete when every event that has been ordered up to then is also in the backing store. Those of
//! [`Log::ordered`] complete as soon as the events have their positions, for the apps that run in
//! this process.
//!
//! The events that are not yet durable are lost if the process fails. Only this process has
//! observed them.
//!
//! # Examples
//!
//! ```
//! use locket_core::{Author, Batch, Log, Outcome, Record, Switched};
//! use locket_log::{Store, storage};
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let store = Store::open(storage("memory:///", None)?).await?;
//! let apps = store.log(Author::Host("server".parse()?)).ordered();
//! let workstation = store.log(Author::Host("workstation".parse()?));
//!
//! let mut batch = Batch::after(workstation.read(&[], None).await.position);
//! batch.publish("workstation", Some(&Switched { number: 1, outcome: Outcome::Switched }));
//! let position = workstation.append(batch).await?;
//!
//! let page = apps.read(&[Switched::key("")], None).await;
//! assert_eq!(page.events[0].position, position);
//! assert_eq!(page.events[0].author, Author::Host("workstation".parse()?));
//! # Ok(())
//! # }
//! ```

mod files;

use std::{
    collections::BTreeMap,
    convert::Infallible,
    io,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use derive_more::Debug;
use futures::{StreamExt as _, stream};
use jiff::Timestamp;
use locket_core::{
    AppendError, Author, Batch, Call, Digest, Encoded, Event, Input, Key, Log, Page, Position,
};
use locket_protocol::log::{self as protocol, Action, File, Rejection};
use object_store::{
    ObjectMeta, ObjectStore, ObjectStoreExt as _, local::LocalFileSystem, parse_url_opts,
    path::Path, prefix::PrefixStore,
};
use tokio::{
    io::AsyncRead,
    select,
    sync::{RwLock, SetOnce, watch},
    time::{Instant, timeout},
};
use url::Url;

use crate::files::{Storage, Value};

/// The number of files that are read at the same time.
const READS: usize = 64;

/// Returns the storage at `url`: a bucket, `gs://<name>`, a directory, `file:///<path>`, or memory,
/// `memory:///`.
///
/// `credential` is the JSON key of the service account that accesses the bucket.
///
/// # Errors
///
/// Returns an error if the URL has another form, or if the credential is invalid.
pub fn storage(url: &str, credential: Option<&str>) -> object_store::Result<Arc<dyn ObjectStore>> {
    let url = Url::parse(url)
        .map_err(|error| object_store::Error::Generic { store: "URL", source: error.into() })?;
    let (storage, path): (Box<dyn ObjectStore>, Path) = if url.scheme() == "file" {
        (Box::new(LocalFileSystem::new().with_fsync(true)), Path::from_url_path(url.path())?)
    } else {
        parse_url_opts(&url, credential.map(|key| ("service_account_key", key)))?
    };
    Ok(Arc::new(PrefixStore::new(storage, path)))
}

/// The log, opened by the one process that serves it.
///
/// All events that are kept are in memory. A process that opens the same storage later replaces this
/// one, which is then [`closed`](Store::closed).
#[derive(Clone, Debug)]
pub struct Store(Arc<Shared>);

/// What the store shares with its task.
#[derive(Debug)]
struct Shared {
    #[debug(skip)]
    log: Mutex<protocol::Log<Value>>,
    /// Notified when events are appended or durable.
    changed: watch::Sender<()>,
    storage: Storage,
    /// Exclusive while blobs are deleted.
    blobs: RwLock<()>,
    /// The time of the opening by the storage, and by the monotonic clock.
    opened: (u64, Instant),
    failure: SetOnce<Error>,
}

impl Store {
    /// Opens the log in `storage`, or creates it.
    ///
    /// # Errors
    ///
    /// Returns an error if the storage can't be read or written.
    pub async fn open(storage: Arc<dyn ObjectStore>) -> Result<Self, Error> {
        let mut files = BTreeMap::new();
        let opened = loop {
            let names = async || files::list::<u64, BTreeMap<_, _>>(&storage, "log").await;
            let before = names().await?;
            // Another process can write until this one has created a file. So only what is new is read,
            // which takes less time than there is between two writes.
            files.retain(|name: &Position, _| before.contains_key(&(*name).into()));
            let new = before.keys().map(|name| Position::from(*name));
            let new: Vec<_> = new.filter(|name| !files.contains_key(name)).collect();
            let mut read = stream::iter(new)
                .map(async |name| (name, files::read(&storage, name).await))
                .buffer_unordered(READS);
            while let Some((name, file)) = read.next().await {
                files.extend(file?.map(|file| (name, file)));
            }
            let name = protocol::next(&files);
            // The other process can also delete a file.
            if files.len() < before.len()
                || !files::create(&storage, name, &File::opening(name)).await?
            {
                continue;
            }
            let mut after = names().await?;
            if let Some(opening) = after.remove(&name.into())
                && after == before
            {
                files.insert(name, File::opening(name));
                break (millis(&opening), Instant::now());
            }
        };
        let blobs = files::list::<blake3::Hash, Vec<_>>(&storage, "blob").await?.into_iter();
        let blobs = blobs.map(|(digest, file)| (digest.into(), millis(&file))).collect();
        let shared = Arc::new(Shared {
            log: Mutex::new(protocol::Log::open(files, blobs).map_err(Error::Missing)?),
            changed: watch::Sender::default(),
            storage,
            blobs: RwLock::default(),
            opened,
            failure: SetOnce::new(),
        });
        let task = Arc::clone(&shared);
        tokio::spawn(async move {
            let Err(error) = select! { it = task.write() => it, it = task.compact() => it };
            drop(task.failure.set(error));
        });
        Ok(Self(shared))
    }

    /// Returns the log for the events of `author`.
    ///
    /// The events of a batch with a call are of this call on the host `author`.
    #[must_use]
    pub fn log(&self, author: Author) -> Local {
        Local { shared: Arc::clone(&self.0), author, is_durable: true, size_factor: 1 }
    }

    /// Waits until this process can't use the log anymore, and returns the reason.
    ///
    /// This is the case if another process has opened the log. No event of this one becomes durable
    /// anymore, so it has to end.
    pub async fn closed(&self) -> &Error {
        self.0.failure.wait().await
    }
}

/// Returns the time at which a file was stored, in milliseconds since 1970.
fn millis(file: &ObjectMeta) -> u64 {
    file.last_modified.timestamp_millis().try_into().unwrap_or_default()
}

impl Shared {
    /// Returns the time by the storage in milliseconds.
    fn now(&self) -> u64 {
        let (time, instant) = self.opened;
        time + u64::try_from(instant.elapsed().as_millis()).unwrap_or(u64::MAX - time)
    }

    fn log(&self) -> MutexGuard<'_, protocol::Log<Value>> {
        self.log.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits until `value` returns a value of the log.
    async fn wait<T>(&self, mut value: impl FnMut(&mut protocol::Log<Value>) -> Option<T>) -> T {
        let mut changed = self.changed.subscribe();
        loop {
            if let Some(value) = value(&mut self.log()) {
                return value;
            }
            changed.changed().await.expect("the log has the sender");
        }
    }

    /// Performs what the log decides until another process has opened it.
    async fn write(&self) -> Result<Infallible, Error> {
        let mut changed = self.changed.subscribe();
        loop {
            changed.mark_unchanged();
            let action = self.log().poll(self.now());
            match action {
                Action::Wait(until) => {
                    let time = Duration::from_millis(until.saturating_sub(self.now()));
                    drop(timeout(time, changed.changed()).await);
                    continue;
                }
                Action::Create(name, file) => {
                    if files::create(&self.storage, name, &file).await? {
                        self.log().created();
                    } else {
                        // Only a later process deletes the file.
                        let file = files::read(&self.storage, name).await?;
                        self.log().exists(&file.ok_or(Error::Replaced)?);
                    }
                }
                // The storage can be unavailable.
                Action::Look(name) => {
                    if let Ok(Some(file)) = files::read(&self.storage, name).await {
                        self.log().exists(&file);
                    }
                }
                Action::Close => return Err(Error::Replaced),
            }
            self.changed.send_replace(());
        }
    }

    /// Runs each compaction, and deletes what it replaces.
    async fn compact(&self) -> Result<Infallible, Error> {
        loop {
            for (name, file) in self.wait(protocol::Log::compact).await {
                let file = files::encode(&file);
                let write = || files::write(&self.storage, files::log(name), &file[..]);
                files::retry(write).await?;
            }
            let _deleting = self.blobs.write().await;
            let (files, blobs) = self.log().compacted(self.now());
            files::delete(&self.storage, files.into_iter().map(files::log)).await?;
            let blobs = blobs.into_iter().map(|digest| files::blob(digest.into()));
            files::delete(&self.storage, blobs).await?;
        }
    }
}

/// The [`Log`] of one author.
#[derive(Clone, Debug)]
pub struct Local {
    shared: Arc<Shared>,
    author: Author,
    /// Whether its futures wait until the events are durable.
    is_durable: bool,
    size_factor: usize,
}

impl Local {
    /// Returns the same log, for which an event has `factor` times its size. A simulation reaches the
    /// limits of the log by it with little data.
    #[doc(hidden)]
    #[must_use]
    pub fn with_size_factor(self, factor: usize) -> Self {
        Self { size_factor: factor, ..self }
    }

    /// Returns `reply`, for a durable log when every event that has been ordered up to now is so.
    async fn release<T>(&self, reply: T) -> T {
        if self.is_durable {
            let last = self.shared.log().position();
            self.shared.wait(|log| log.is_durable(last).then_some(())).await;
        }
        reply
    }

    /// Returns a batch as the log orders it.
    fn batch(&self, Batch { id, after, call, reads, events }: Batch) -> protocol::Batch<Value> {
        let author = match (&self.author, call) {
            (Author::Host(host), Some(call)) => Author::App(call, host.clone()),
            (author, _) => author.clone(),
        };
        let (mut named, mut request) = (Vec::new(), None);
        if let Author::App(Call { configuration, input, .. }, _) = &author {
            named.push(*configuration);
            match input {
                Input::Event(position) => named.push(*position),
                Input::Request(digest) => request = Some(digest),
            }
        }
        let event = |(key, value): (Key, Option<Encoded>)| {
            let blobs = value.iter().flat_map(Encoded::blobs).chain(request);
            // The rest of an event takes about 200 bytes.
            let size =
                200 + key.to_string().len() + value.as_ref().map_or(0, |it| it.bytes().len());
            protocol::Event {
                is_removal: value.is_none(),
                events: named.clone(),
                blobs: blobs.map(|digest| (*digest).into()).collect(),
                size: size * self.size_factor,
                key,
                value: Value { value, author: author.clone() },
            }
        };
        let events = events.into_iter().map(event).collect();
        protocol::Batch { id, after, reads: reads.into_iter().collect(), events }
    }
}

/// Returns a page as a reader receives it.
fn page(protocol::Page { events, position }: protocol::Page<Value>) -> Page {
    let event = |protocol::Ordered { position, time, event, .. }: protocol::Ordered<Value>| {
        let time = i64::try_from(time).ok().and_then(|it| Timestamp::from_millisecond(it).ok());
        let (time, Value { value, author }) = (time.unwrap_or(Timestamp::MAX), event.value);
        Event { key: event.key, value, position, time, author }
    };
    Page { events: events.into_iter().map(event).collect(), position }
}

impl Log for Local {
    fn ordered(&self) -> Self {
        Self { is_durable: false, ..self.clone() }
    }

    async fn read(&self, prefixes: &[Key], after: Option<Position>) -> Page {
        let page = if let Some(mut after) = after {
            let following = |log: &mut protocol::Log<Value>| {
                let page = log.following(prefixes, after);
                after = page.position;
                (!page.events.is_empty()).then_some(page)
            };
            self.shared.wait(following).await
        } else {
            self.shared.log().current(prefixes)
        };
        self.release(self::page(page)).await
    }

    async fn append(&self, batch: Batch) -> Result<Position, AppendError> {
        let (batch, shared) = (self.batch(batch), &self.shared);
        let result = loop {
            let append = |log: &mut protocol::Log<Value>| {
                let time = Timestamp::now().as_millisecond().try_into().unwrap_or_default();
                log.has_room().then(|| log.append(batch.clone(), time, shared.now()))
            };
            let result = shared.wait(append).await;
            shared.changed.send_replace(());
            let Err(Rejection::MissingBlob(digest)) = result else { break result };
            // The process that had opened the log before can have stored the blob.
            let _storing = shared.blobs.read().await;
            if shared.storage.head(&files::blob(digest.into())).await.is_err() {
                break result;
            }
            shared.log().stored(digest, shared.now());
        };
        let result = result.map_err(|rejection| match rejection {
            Rejection::Conflict => AppendError::Conflict,
            Rejection::MissingBlob(digest) => AppendError::MissingBlob(digest.into()),
            Rejection::TooLarge(key) => AppendError::TooLarge(key),
        });
        self.release(result).await
    }

    async fn store(&self, contents: impl AsyncRead + Send) -> io::Result<Digest> {
        let (digest, contents) = files::receive(contents).await?;
        let shared = &self.shared;
        let storing = shared.blobs.read().await;
        files::store(&shared.storage, digest, contents).await?;
        shared.log().stored(digest.into(), shared.now());
        drop(storing);
        self.release(Ok(digest)).await
    }

    async fn load(&self, digest: Digest, offset: u64) -> Option<impl AsyncRead + Send> {
        self.release(files::load(&self.shared.storage, digest, offset).await).await
    }
}

/// An error that closes the log.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Another process has opened the log.
    #[error("another process has opened the log")]
    Replaced,
    /// The storage does not have the file with an event.
    #[error("the storage has no file with the position {0}")]
    Missing(Position),
    /// The storage can't be read or written, or a file in it can't be decoded.
    #[error("the storage is not accessible: {0}")]
    Storage(#[from] io::Error),
}
