//! The native component `blob`: the host's store of blobs on iroh-blobs, served to components
//! through `locket:blobstore` ([`add_to_linker`]).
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
//! Every host holds what it wrote, read or pulled for a day. A store host keeps, beside that, the
//! blobs the newest objects of every container the declaration grants name: it holds each
//! container as a [`Table`](log::Table) and pulls each blob an event names from the kernel of the event's
//! author. Before each sweep of iroh-blobs' collector it reads what the tables name, and the
//! collector deletes the rest.
//!
//! `blob` reads and appends a container's events through [`log::Log`], holds by the time of a
//! [`HostWallClock`], and reaches another kernel's store on the kernel's endpoint: a stream of
//! iroh-blobs' protocol to the id the declaration lists for a component's host, or to the
//! locket's for the operator's.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use log::{Log, Table};
use net::Stream;
use schema::blob::Object;
use schema::declaration::{Declaration, Mode};
use schema::identity::{Id, Locket};
use schema::{Hash, Name, Principal, Topic};
use tokio::sync::watch;
use tokio_util::task::AbortOnDropHandle;
use wasmtime_wasi::HostWallClock;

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

/// The other kernels' stores, reached on the kernel's endpoint.
#[derive(Debug, Clone)]
pub(crate) struct Kernels {
    endpoint: net::Endpoint,
    /// The locket's id: the operator's endpoint's.
    locket: Id<Locket>,
    /// The declaration the kernel applies, which lists each host's id.
    declaration: watch::Receiver<Option<Arc<Declaration>>>,
}

impl Kernels {
    /// Opens a stream of iroh-blobs' protocol to the store of the kernel `kernel` acts from: a
    /// component's host's, as the declaration lists its id, or the operator's.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::NotFound`] where no declaration lists the host, or `kernel` is nobody;
    /// the endpoint's error where the kernel is not reached.
    pub(crate) async fn open(&self, kernel: &Principal) -> io::Result<Stream> {
        let peer = match kernel {
            Principal::Component(placement) => {
                let declaration = self.declaration.borrow();
                let declaration = declaration.as_ref();
                let host =
                    declaration.and_then(|declaration| declaration.hosts.get(&placement.host));
                host.map(|host| host.id.into())
            }
            Principal::Operator => Some(self.locket.into()),
            Principal::Anonymous => None,
        };
        let peer = peer.ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("no endpoint of {kernel}"))
        })?;
        let stream = self.endpoint.open(peer, iroh_blobs::ALPN).await;
        stream.map_err(io::Error::other)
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
    /// Opens `blob` of the kernel of `host`, `None` for the operator's, of the locket `locket`:
    /// its store in `room`, pulling from the other kernels' on `endpoint`, its objects events of
    /// `log`, whose author, `blob` of the host or the operator, is its own principal; holding
    /// what it writes and reads for a day by `clock`'s time, swept each `collect` ([`COLLECT`] on
    /// a host).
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
        locket: Id<Locket>,
        log: Log,
        endpoint: net::Endpoint,
        room: Room,
        clock: Arc<dyn HostWallClock + Send + Sync>,
        collect: Duration,
    ) -> io::Result<Component> {
        let own = log.author().clone();
        let declaration = watch::Sender::new(None);
        let kernels = Kernels {
            endpoint,
            locket,
            declaration: declaration.subscribe(),
        };
        let (store, asked) = Store::open(room, own, kernels, clock, collect).await?;
        let shared = Arc::new(Shared {
            host,
            log,
            store,
            declaration,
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
