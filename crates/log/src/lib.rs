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

mod blobs;
mod events;

use std::{future::pending, io, sync::Arc, time::Duration};

use derive_more::Debug;
use jiff::Timestamp;
use locket_core::{AppendError, Author, Batch, Digest, DurableLog, Key, Log, Page, Position};
use slatedb::object_store::{
    self, ObjectStore, local::LocalFileSystem, parse_url_opts, path::Path, prefix::PrefixStore,
};
use tokio::{
    io::AsyncRead,
    sync::{Mutex, SetOnce, watch},
    time::sleep,
};
use url::Url;

use crate::{blobs::Blobs, events::Events};

/// The time between the first event that is not durable and the write that contains it.
const WRITE_DELAY: Duration = Duration::from_millis(3);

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
        let directory = LocalFileSystem::new().with_fsync(true);
        (Box::new(directory), Path::from_url_path(url.path())?)
    } else {
        parse_url_opts(&url, credential.map(|key| ("service_account_key", key)))?
    };
    Ok(Arc::new(PrefixStore::new(storage, path)))
}

/// The log, opened by the one process that serves it.
///
/// A process that opens the same storage later takes the log over, and this one is
/// [`closed`](Store::closed).
#[derive(Clone, Debug)]
pub struct Store {
    events: Events,
    storage: Arc<dyn ObjectStore>,
    /// The blobs in the storage. An append holds the lock, so one is ordered at a time.
    blobs: Arc<Mutex<Blobs>>,
    /// Notifies of an append.
    appended: watch::Sender<()>,
    failure: Arc<SetOnce<Error>>,
}

impl Store {
    /// Opens the log in `storage`, or creates it.
    ///
    /// A task then deletes the blobs that no current event has referenced for 30 days.
    ///
    /// # Errors
    ///
    /// Returns an error if the storage can't be read or written.
    pub async fn open(storage: Arc<dyn ObjectStore>) -> Result<Self, Error> {
        let events = Events::open(Arc::clone(&storage)).await?;
        let start = Timestamp::now() - blobs::RETENTION;
        let blobs = blobs::list(&storage, start).await?;
        let store = Self {
            events,
            storage,
            blobs: Arc::new(Mutex::new(blobs)),
            appended: watch::Sender::new(()),
            failure: Arc::default(),
        };
        let (events, failure) = (store.events.clone(), Arc::clone(&store.failure));
        let appended = store.appended.subscribe();
        tokio::spawn(async move {
            if let Err(error) = write(events, appended).await {
                drop(failure.set(error));
            }
        });
        let Self { events, storage, blobs, .. } = store.clone();
        tokio::spawn(async move {
            // What an error leaves behind is deleted when the log is opened again.
            drop(blobs::expire(&storage, &events, &blobs, start).await);
        });
        Ok(store)
    }

    /// Returns the log for the apps in this process, whose events are of `author`.
    ///
    /// The events of a batch with an app are of this app on the host `author`.
    #[must_use]
    pub fn ordered(&self, author: Author) -> Ordered {
        Ordered { store: self.clone(), author }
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
    /// This is the case if another process has opened the log. The futures of this one remain
    /// pending, so it has to end.
    pub async fn closed(&self) -> &Error {
        self.failure.wait().await
    }

    /// Returns the value of `result`. An error closes the log, and the future remains pending.
    async fn available<T>(&self, result: Result<T, impl Into<Error>>) -> T {
        match result {
            Ok(value) => value,
            Err(error) => {
                drop(self.failure.set(error.into()));
                pending().await
            }
        }
    }
}

/// Writes the events to the storage, [`WRITE_DELAY`] after the first that is not durable.
///
/// Returns an error when the log is closed.
async fn write(events: Events, mut appended: watch::Receiver<()>) -> Result<(), Error> {
    loop {
        tokio::select! {
            changed = appended.changed() => if changed.is_err() { return Ok(()) },
            () = events.closed() => {}
        }
        sleep(WRITE_DELAY).await;
        appended.mark_unchanged();
        events.write().await?;
    }
}

/// The [`Log`] whose futures complete when the events are ordered.
#[derive(Clone, Debug)]
pub struct Ordered {
    store: Store,
    author: Author,
}

impl Log for Ordered {
    async fn read(&self, prefixes: &[Key], after: Option<Position>) -> Page {
        let Store { events, appended, .. } = &self.store;
        let Some(mut after) = after else {
            return self.store.available(events.current(prefixes).await).await;
        };
        let mut appended = appended.subscribe();
        loop {
            let page = self.store.available(events.following(prefixes, after).await).await;
            if !page.events.is_empty() {
                return page;
            }
            after = page.position;
            appended.changed().await.expect("the store has the sender");
        }
    }

    async fn append(&self, batch: Batch) -> Result<Position, AppendError> {
        let author = match (&self.author, &batch.call) {
            (Author::Host(host), Some(call)) => Author::App(call.clone(), host.clone()),
            (author, _) => author.clone(),
        };
        let Store { events, blobs, appended, .. } = self.store.clone();
        // The task completes also if the caller drops the future.
        let append = tokio::spawn(async move {
            let position = events.append(batch, author, &mut *blobs.lock().await).await;
            appended.send_replace(());
            position
        });
        self.store.available(append.await.expect("an append does not panic")).await
    }

    async fn store(&self, contents: impl AsyncRead + Send) -> io::Result<Digest> {
        let (digest, contents) = blobs::receive(contents).await?;
        self.store.blobs.lock().await.entry(digest).and_modify(|is_used| *is_used = true);
        let stored = blobs::write(&self.store.storage, digest, contents).await;
        self.store.available(stored).await;
        self.store.blobs.lock().await.insert(digest, true);
        Ok(digest)
    }

    async fn load(&self, digest: Digest) -> Option<impl AsyncRead + Send> {
        self.store.available(blobs::read(&self.store.storage, digest).await).await
    }
}

/// The [`Log`] whose futures complete when every event that has been ordered up to then is durable.
#[derive(Clone, Debug)]
pub struct Durable(Ordered);

impl Durable {
    /// Returns `reply` when every event that has been ordered up to now is durable.
    async fn release<T>(&self, reply: T) -> T {
        let store = &self.0.store;
        store.available(store.events.durable().await).await;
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
    /// The events can't be read or written, or another process has opened the log.
    #[error("failed to access the events")]
    Events(#[from] slatedb::Error),
    /// A stored event can't be decoded.
    #[error("failed to decode a stored event")]
    Encoding(#[from] postcard::Error),
    /// A blob can't be read or written.
    #[error("failed to access the blobs")]
    Blobs(#[from] io::Error),
}
