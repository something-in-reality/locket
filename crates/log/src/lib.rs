//! The log of a locket in a bucket, a directory or memory.
//!
//! The log host opens the [`Store`]. It has two implementations of [`Log`], which differ in when
//! their futures complete:
//!
//! - [`Ordered`] completes as soon as the events have their positions. It is for the apps that run
//!   in this process.
//! - [`Durable`] completes when every event that has been ordered up to then is also in the backing
//!   store. It is for everything that leaves this process: a reply to another host, an effect, or a
//!   web response.
//!
//! The events that are not yet durable are lost if the process fails. Only this process has
//! observed them.
//!
//! # Examples
//!
//! ```
//! use locket_core::{Author, Batch, Key, Log, Outcome, Switched};
//! use locket_log::{Store, storage};
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let store = Store::open(storage("memory:///", None)?).await?;
//! let apps = store.ordered(Author::Host("server".parse()?));
//! let workstation = store.durable(Author::Host("workstation".parse()?));
//!
//! let mut batch = Batch::after(workstation.read(&[], None).await.position);
//! batch.publish("workstation", Some(&Switched { number: 1, outcome: Outcome::Switched }));
//! let position = workstation.append(batch).await?;
//!
//! let page = apps.read(&[Key::of::<Switched>("")], None).await;
//! assert_eq!(page.events[0].position, position);
//! assert_eq!(page.events[0].author, Author::Host("workstation".parse()?));
//! # Ok(())
//! # }
//! ```

mod events;
mod files;

use std::{
    future::pending,
    io::{self, Cursor},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use derive_more::Debug;
use jiff::Timestamp;
use locket_core::{AppendError, Author, Batch, Digest, DurableLog, Key, Log, Page, Position};
use object_store::{
    ObjectStore, ObjectStoreExt as _, local::LocalFileSystem, parse_url_opts, path::Path,
    prefix::PrefixStore,
};
use tokio::{
    io::AsyncRead,
    sync::{RwLock, SetOnce, watch},
    time::{sleep, timeout},
};
use url::Url;

use crate::{
    events::Events,
    files::{Files, Storage},
};

/// The time between the first event that is not durable and the write that contains it.
const WRITE_DELAY: Duration = Duration::from_millis(3);

/// The size in bytes of the events that are not durable, above which an append waits.
///
/// One request writes all of them, and `object_store` cancels a request after 30 s. So the log needs
/// an uplink of 4.5 Mbit/s after an outage. A batch of any size is appended once the events before it
/// are within the limit.
const PENDING: usize = 16 << 20;

/// The time after which a process that has written nothing looks whether it was replaced.
const IDLE: Duration = Duration::from_mins(1);

/// The time that an event is kept after it was live, and a blob after it was stored or referenced.
const RETENTION: Duration = Duration::from_hours(30 * 24);

/// The number of files after which a snapshot is written.
const SNAPSHOT: u64 = 1000;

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
    events: Mutex<Events>,
    storage: Storage,
    /// Shared while a blob is stored, and exclusive while blobs are deleted.
    blobs: RwLock<()>,
    /// The position of the last event.
    appended: watch::Sender<Position>,
    /// The position of the last durable event.
    durable: watch::Sender<Position>,
    failure: SetOnce<Error>,
}

impl Store {
    /// Opens the log in `storage`, or creates it.
    ///
    /// # Errors
    ///
    /// Returns an error if the storage can't be read or written.
    pub async fn open(storage: Arc<dyn ObjectStore>) -> Result<Self, Error> {
        let mut events = Events::default();
        let files = Files::open(Arc::clone(&storage), &mut events).await?;
        let blobs = files::list::<blake3::Hash>(&storage, "blobs", 0).await?.into_iter();
        events.blobs = blobs.map(|(digest, _)| digest.into()).collect();
        let shared = Arc::new(Shared {
            appended: watch::Sender::new(events.position),
            durable: watch::Sender::new(events.position),
            events: Mutex::new(events),
            storage,
            blobs: RwLock::default(),
            failure: SetOnce::new(),
        });
        let writer = Arc::clone(&shared);
        tokio::spawn(async move {
            let Err(error) = writer.write(files).await;
            drop(writer.failure.set(error));
        });
        Ok(Self(shared))
    }

    /// Returns the log for the apps in this process, whose events are of `author`.
    ///
    /// The events of a batch with an app are of this app on the host `author`.
    #[must_use]
    pub fn ordered(&self, author: Author) -> Ordered {
        Ordered { log: Arc::clone(&self.0), author }
    }

    /// Returns the log for everything that leaves this process, whose events are of `author`.
    ///
    /// The events of a batch with an app are of this app on the host `author`.
    #[must_use]
    pub fn durable(&self, author: Author) -> Durable {
        Durable(self.ordered(author))
    }

    /// Waits until this process can't use the log anymore, and returns the reason.
    ///
    /// This is the case if another process has opened the log. No event of this one becomes durable
    /// anymore, so it has to end.
    pub async fn closed(&self) -> &Error {
        self.0.failure.wait().await
    }
}

impl Shared {
    fn events(&self) -> MutexGuard<'_, Events> {
        self.events.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns the value of `result`. An error closes the log, and the future remains pending.
    async fn available<T>(&self, result: io::Result<T>) -> T {
        match result {
            Ok(value) => value,
            Err(error) => {
                drop(self.failure.set(error.into()));
                pending().await
            }
        }
    }

    /// Waits until a write has made `condition` true of the position of the last durable event.
    async fn written(&self, condition: impl FnMut(&Position) -> bool) {
        self.durable.subscribe().wait_for(condition).await.expect("the log has the sender");
    }

    /// Writes the events to the storage, [`WRITE_DELAY`] after the first that is not durable, until
    /// another process has opened the log.
    async fn write(self: &Arc<Self>, mut files: Files) -> Result<std::convert::Infallible, Error> {
        let mut appended = self.appended.subscribe();
        loop {
            let durable = *self.durable.borrow();
            while timeout(IDLE, appended.wait_for(|last| *last > durable)).await.is_err() {
                if files.is_replaced().await {
                    return Err(Error::Replaced);
                }
            }
            sleep(WRITE_DELAY).await;
            let next = |it: MutexGuard<'_, Events>| (it.file(durable, it.position), it.pending);
            let (mut file, size) = next(self.events());
            if !files.create(&mut file).await? {
                return Err(Error::Replaced);
            }
            self.events().pending -= size;
            self.durable.send_replace(file.position);
            if files.number.is_multiple_of(SNAPSHOT) {
                let (shared, number, last) = (Arc::clone(self), files.number, file.position);
                // What an error leaves behind is deleted after the next snapshot.
                tokio::spawn(async move { drop(shared.write_snapshot(number, last).await) });
            }
        }
    }

    /// Writes a snapshot of the events up to `last`, which the file `number` contains, and deletes what
    /// is not kept.
    async fn write_snapshot(&self, number: u64, last: Position) -> io::Result<()> {
        let snapshot = files::encode(&self.events().file(Position::default(), last));
        let snapshot = files::Contents::Left(Cursor::new(snapshot));
        files::write(&self.storage, files::path("snapshot", number), snapshot).await?;
        // Times of the storage are compared with each other, and not with the clock of this host.
        let snapshots = files::list::<u64>(&self.storage, "snapshot", 0).await?;
        let now = snapshots.iter().map(|(_, file)| file.last_modified).max().unwrap_or_default();
        let start = now - RETENTION;
        let old = files::list::<u64>(&self.storage, "log", 0).await?.into_iter();
        let old = old.filter(|(_, file)| file.last_modified < start && file.size > 0);
        for (_, file) in snapshots.into_iter().chain(old).filter(|(old, _)| *old < number) {
            self.storage.delete(&file.location).await?;
        }
        let _deleting = self.blobs.write().await;
        let mut blobs = files::list::<blake3::Hash>(&self.storage, "blobs", 0).await?;
        blobs.retain(|(_, file)| file.last_modified < start);
        let old = blobs.into_iter().map(|(digest, _)| digest.into()).collect();
        let start = Timestamp::from_millisecond(start.timestamp_millis()).unwrap_or(Timestamp::MIN);
        let expired = self.events().expire(start, old);
        for digest in expired {
            self.storage.delete(&files::blob(digest)).await?;
        }
        Ok(())
    }
}

/// The [`Log`] whose futures complete when the events are ordered.
#[derive(Clone, Debug)]
pub struct Ordered {
    log: Arc<Shared>,
    author: Author,
}

impl Log for Ordered {
    async fn read(&self, prefixes: &[Key], after: Option<Position>) -> Page {
        let Some(mut after) = after else { return self.log.events().current(prefixes) };
        let mut appended = self.log.appended.subscribe();
        loop {
            let page = self.log.events().following(prefixes, after);
            if !page.events.is_empty() {
                return page;
            }
            after = page.position;
            appended.changed().await.expect("the log has the sender");
        }
    }

    async fn append(&self, batch: Batch) -> Result<Position, AppendError> {
        let author = match (&self.author, &batch.call) {
            (Author::Host(host), Some(call)) => Author::App(call.clone(), host.clone()),
            (author, _) => author.clone(),
        };
        loop {
            self.log.written(|_| self.log.events().pending <= PENDING).await;
            let result = self.log.events().append(&batch, &author);
            self.log.appended.send_replace(self.log.events().position);
            let Err(AppendError::MissingBlob(digest)) = result else { return result };
            // The process that had opened the log before can have stored the blob.
            let _storing = self.log.blobs.read().await;
            if self.log.storage.head(&files::blob(digest)).await.is_err() {
                return result;
            }
            self.log.events().blobs.insert(digest);
        }
    }

    async fn store(&self, contents: impl AsyncRead + Send) -> io::Result<Digest> {
        let (digest, contents) = files::receive(contents).await?;
        let _storing = self.log.blobs.read().await;
        let path = files::blob(digest);
        self.log.available(files::write(&self.log.storage, path, contents).await).await;
        self.log.events().blobs.insert(digest);
        Ok(digest)
    }

    async fn load(&self, digest: Digest) -> Option<impl AsyncRead + Send> {
        self.log.available(files::read_blob(&self.log.storage, digest).await).await
    }
}

/// The [`Log`] whose futures complete when every event that has been ordered up to then is durable.
#[derive(Clone, Debug)]
pub struct Durable(Ordered);

impl Durable {
    /// Returns `reply` when every event that has been ordered up to now is durable.
    async fn release<T>(&self, reply: T) -> T {
        let last = self.0.log.events().position;
        // A log that is closed does not reply.
        self.0.log.written(|it| *it >= last && !self.0.log.failure.initialized()).await;
        reply
    }
}

impl DurableLog for Durable {}

impl Log for Durable {
    async fn read(&self, prefixes: &[Key], after: Option<Position>) -> Page {
        self.release(self.0.read(prefixes, after).await).await
    }

    async fn append(&self, batch: Batch) -> Result<Position, AppendError> {
        self.release(self.0.append(batch).await).await
    }

    async fn store(&self, contents: impl AsyncRead + Send) -> io::Result<Digest> {
        self.release(self.0.store(contents).await).await
    }

    async fn load(&self, digest: Digest) -> Option<impl AsyncRead + Send> {
        self.release(self.0.load(digest).await).await
    }
}

/// An error that closes the log.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Another process has opened the log.
    #[error("another process has opened the log")]
    Replaced,
    /// The storage can't be read or written, or a file in it can't be decoded.
    #[error("the storage is not accessible: {0}")]
    Storage(#[from] io::Error),
}
