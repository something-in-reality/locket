//! The native component `blob`: the host's store of blobs on iroh-blobs, from which a kernel
//! loads its components ([`Component::read`]), served to components through `locket:blobstore`
//! ([`add_to_linker`]).
//!
//! A container is a topic of the log, and an object an event of it: the key is the object's name,
//! the value the postcard of an [`Object`](schema::blob::Object), the blob the name is bound to.
//! Writing an object adds its content to the host's store as it streams and, where it ends whole
//! and its future resolves `ok`, appends the event with the writer as its author. Reading one
//! streams the blob, pulled first from the kernel of the event's author and then from the store
//! hosts where this host lacks it. Removing, copying and moving objects append events and move no
//! bytes. An object's media type is its name's, as a file's is.
//!
//! A component reaches only the containers its grant states: `Read`, or `Write`, which also reads.
//!
//! Every host holds what it wrote, read or pulled for a day, and the components of its kernel's
//! release. A store host keeps, beside that, the blobs the newest objects of every container the
//! declaration grants name, and the newest declaration's components: it holds each container as
//! a [`Table`](log::Table) and pulls each blob an event names from the kernel of the event's
//! author. Before each sweep of iroh-blobs' collector it reads what the tables name, and the
//! collector deletes the rest.
//!
//! `blob` reads and appends a container's events through [`log::Log`]. What else it needs of the
//! rest it states: a stream of iroh-blobs' protocol to another kernel ([`Network`]), and the time
//! ([`Clock`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use futures::future::BoxFuture;
use log::{Log, Table};
use schema::blob::Object;
use schema::declaration::{Declaration, Mode};
use schema::{Hash, Name, Principal, Topic};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::watch;
use tokio_util::task::AbortOnDropHandle;

use objects::Objects;
use store::Store;

pub use error::Error;
pub use link::{View, add_to_linker};
pub use store::{COLLECT, Room};

mod error;
mod keep;
mod link;
mod objects;
mod store;
mod streams;

/// How `blob` reaches another kernel's store.
pub trait Network: Send + Sync + 'static {
    /// Opens a stream of iroh-blobs' protocol to the store of the kernel `kernel` acts from: a
    /// component's host's, or the operator's.
    ///
    /// # Errors
    ///
    /// The error of a kernel not reached.
    fn open(&self, kernel: &Principal) -> BoxFuture<'static, io::Result<Stream>>;
}

/// The time a store holds what it writes and reads by.
pub trait Clock: Send + Sync + 'static {
    /// Returns the time since the Unix epoch.
    fn now(&self) -> Duration;
}

/// A stream of bytes each way between two stores.
pub struct Stream {
    /// What this side writes. Dropping it ends what the peer reads.
    pub send: Pin<Box<dyn AsyncWrite + Send + Sync>>,
    /// What the peer writes.
    pub recv: Pin<Box<dyn AsyncRead + Send + Sync>>,
}

impl fmt::Debug for Stream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Stream").finish_non_exhaustive()
    }
}

/// The native component `blob` of one kernel. Clones share the component.
#[derive(Debug, Clone)]
pub struct Component {
    shared: Arc<Shared>,
    /// Its tasks: the answers to the collector's questions, and the following of containers on a
    /// store host; aborted once the last clone is dropped.
    _tasks: Arc<[AbortOnDropHandle<()>; 2]>,
}

/// What a [`Component`], its tasks and the objects of each of its importers share.
pub(crate) struct Shared {
    /// The host of its kernel; `None` for the operator's.
    pub(crate) host: Option<Name>,
    /// The log, as `blob` of the host, or the operator, reaches it.
    pub(crate) log: Log,
    /// The host's store.
    pub(crate) store: Store,
    /// The declaration the kernel applies.
    declaration: watch::Sender<Option<Arc<Declaration>>>,
    /// The containers this host follows: every one the declaration grants on a store host, and
    /// none elsewhere.
    followed: watch::Sender<BTreeSet<Topic>>,
    /// The table of each container followed, once its events are read.
    pub(crate) tables: Mutex<BTreeMap<Topic, watch::Receiver<Table<Object>>>>,
}

impl fmt::Debug for Shared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shared")
            .field("log", &self.log)
            .finish_non_exhaustive()
    }
}

/// Returns the guard of `mutex`, whose state every holder leaves whole.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    /// Returns the declaration the kernel applies.
    pub(crate) fn declaration(&self) -> Option<Arc<Declaration>> {
        self.declaration.borrow().clone()
    }

    /// Returns the kernels to pull a blob from: that of `first` where named, then each store
    /// host's of the newest declaration.
    pub(crate) fn providers(&self, first: Option<&Principal>) -> Vec<Principal> {
        let declaration = self.declaration();
        objects::providers(declaration.as_deref(), first)
    }
}

impl Component {
    /// Opens `blob` of the kernel of `host`, `None` for the operator's: its store in `room`,
    /// pulling through `network`, its objects events of `log`, whose author, `blob` of the host
    /// or the operator, is its own principal; holding what it writes and reads for a day by
    /// `clock`'s time, swept each `collect` ([`COLLECT`] on a host).
    ///
    /// # Errors
    ///
    /// Returns iroh-blobs' error where the store on disk does not open.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime.
    pub async fn open(
        host: Option<Name>,
        log: Log,
        network: impl Network,
        room: Room,
        clock: impl Clock,
        collect: Duration,
    ) -> io::Result<Component> {
        let own = log.author().clone();
        let network: Arc<dyn Network> = Arc::new(network);
        let clock: Arc<dyn Clock> = Arc::new(clock);
        let (store, asked) = Store::open(room, own, network, clock, collect).await?;
        let shared = Arc::new(Shared {
            host,
            log,
            store,
            declaration: watch::Sender::new(None),
            followed: watch::Sender::new(BTreeSet::new()),
            tables: Mutex::default(),
        });
        let weak = Arc::downgrade(&shared);
        let tasks = [
            tokio::spawn(keep::protect(weak.clone(), asked)),
            tokio::spawn(keep::follow(weak, shared.followed.subscribe())),
        ];
        Ok(Component {
            shared,
            _tasks: Arc::new(tasks.map(AbortOnDropHandle::new)),
        })
    }

    /// Brings the component to `declaration`: the store hosts it pulls from, and the containers
    /// it follows on a store host.
    pub fn apply(&self, declaration: &Arc<Declaration>) {
        let followed = match &self.shared.host {
            Some(host) => keep::followed(declaration, host),
            None => BTreeSet::new(),
        };
        self.shared
            .declaration
            .send_replace(Some(declaration.clone()));
        self.shared.followed.send_if_modified(|held| {
            let changed = *held != followed;
            *held = followed;
            changed
        });
    }

    /// Returns the context of an importer that acts as `author`, granted `containers`: what
    /// [`add_to_linker`]'s host functions reach.
    #[must_use]
    pub fn context(&self, author: Principal, containers: BTreeMap<Topic, Mode>) -> Context {
        Context(Objects {
            log: self.shared.log.by(author),
            shared: self.shared.clone(),
            grants: Arc::new(containers),
        })
    }

    /// Adds each component of the release in `dir`, `<name>/component.wasm`, held in place of an
    /// earlier release's.
    ///
    /// # Errors
    ///
    /// Returns the error of a file that does not read, or of the store.
    pub async fn release(&self, dir: &Path) -> io::Result<()> {
        self.shared.store.release(dir).await
    }

    /// Returns the bytes of the blob `hash`: the host's, or pulled from a store host where this
    /// host lacks it.
    ///
    /// # Errors
    ///
    /// As [`Error`] states; [`Error::Unheld`] where no store host serves it.
    pub async fn read(&self, hash: Hash) -> Result<Bytes, Error> {
        let providers = self.shared.providers(None);
        self.shared.store.bytes(hash, &providers).await
    }

    /// Serves `stream`, one request of iroh-blobs' protocol from another kernel's store.
    pub async fn serve(&self, stream: Stream) {
        self.shared.store.serve(stream).await;
    }

    /// Returns whether the host's store holds the blob `hash` whole.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] where the store fails.
    pub async fn holds(&self, hash: Hash) -> Result<bool, Error> {
        self.shared.store.holds(hash).await
    }

    /// Adds `bytes` to the host's store, held for a day as a write is, and named by no event;
    /// returns its hash.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] where the store fails.
    #[cfg(feature = "test-utils")]
    pub async fn add(&self, bytes: impl Into<Vec<u8>>) -> Result<Hash, Error> {
        self.shared.store.add_bytes(bytes.into()).await
    }

    /// Waits until a sweep the collector begins after this call has ended, or been skipped.
    #[cfg(feature = "test-utils")]
    pub async fn swept(&self) {
        self.shared.store.swept().await;
    }
}

/// What an importer's host functions reach: the containers its grant states, read and written as
/// its principal.
#[derive(Clone)]
pub struct Context(pub(crate) Objects);

impl fmt::Debug for Context {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Context").field(self.0.log.author()).finish()
    }
}
