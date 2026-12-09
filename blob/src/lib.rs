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
//! declaration grants name, and the newest declaration's components: it follows each container
//! and pulls each blob an event names from the kernel of the event's author. Before each sweep of
//! iroh-blobs' collector it reads what the log names, and the collector deletes the rest.
//!
//! What `blob` needs of the rest it states: the log ([`Log`]), a stream of iroh-blobs' protocol to
//! another kernel ([`Network`]), and the time ([`Clock`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::future::BoxFuture;
use schema::declaration::{Declaration, Mode};
use schema::log::{Event, Offset, Put};
use schema::{Hash, Name, Placement, Principal, Topic, native};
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

/// The log, as `blob` reads and appends a container's events, each as `author`.
pub trait Log: Send + Sync + 'static {
    /// Returns the newest event of `key` on `topic`, or `None` where it holds none.
    ///
    /// # Errors
    ///
    /// [`schema::Error::Retry`] where the log does not answer now, [`schema::Error::Reject`]
    /// where it refuses `author`.
    fn get(
        &self,
        author: &Principal,
        topic: &Topic,
        key: &str,
    ) -> BoxFuture<'static, schema::Result<Option<Event>>>;

    /// Returns up to `limit` keys of `topic` that hold a value, after `after` where given.
    ///
    /// # Errors
    ///
    /// As [`Log::get`].
    fn keys(
        &self,
        author: &Principal,
        topic: &Topic,
        after: Option<&str>,
        limit: usize,
    ) -> BoxFuture<'static, schema::Result<Vec<String>>>;

    /// Returns up to `limit` events of `topic` from `from`, in order.
    ///
    /// # Errors
    ///
    /// As [`Log::get`].
    fn range(
        &self,
        author: &Principal,
        topic: &Topic,
        from: Offset,
        limit: usize,
    ) -> BoxFuture<'static, schema::Result<Vec<Event>>>;

    /// Waits for the first event of `topic` at or after `from`.
    ///
    /// # Errors
    ///
    /// As [`Log::get`].
    fn next(
        &self,
        author: &Principal,
        topic: &Topic,
        from: Offset,
    ) -> BoxFuture<'static, schema::Result<Event>>;

    /// Appends `puts`, every one or none; a put with a condition appends only while it holds.
    ///
    /// # Errors
    ///
    /// As [`Log::get`], and [`schema::Error::Reject`] where a condition does not hold.
    fn append(&self, author: &Principal, puts: Vec<Put>) -> BoxFuture<'static, schema::Result<()>>;
}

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
    /// `blob`'s own principal: `blob` of the host, or the operator.
    pub(crate) own: Principal,
    /// The log.
    log: Arc<dyn Log>,
    /// The host's store.
    pub(crate) store: Store,
    /// The declaration the kernel applies.
    declaration: watch::Sender<Option<Arc<Declaration>>>,
    /// The containers this host follows: every one the declaration grants on a store host, and
    /// none elsewhere.
    followed: watch::Sender<BTreeSet<Topic>>,
}

impl fmt::Debug for Shared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shared")
            .field("own", &self.own)
            .finish_non_exhaustive()
    }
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

    /// Returns the newest event of `key` on `topic`, as `author` reads it.
    pub(crate) async fn get(
        &self,
        author: &Principal,
        topic: &Topic,
        key: &str,
    ) -> Result<Option<Event>, Error> {
        self.log.get(author, topic, key).await.map_err(Error::Log)
    }

    /// Returns up to `limit` keys of `topic` that hold a value, after `after`, as `author` reads
    /// them.
    pub(crate) async fn keys(
        &self,
        author: &Principal,
        topic: &Topic,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<String>, Error> {
        let keys = self.log.keys(author, topic, after, limit);
        keys.await.map_err(Error::Log)
    }

    /// Returns up to `limit` events of `topic` from `from`, as `blob` reads them.
    pub(crate) async fn range(
        &self,
        topic: &Topic,
        from: Offset,
        limit: usize,
    ) -> Result<Vec<Event>, Error> {
        let range = self.log.range(&self.own, topic, from, limit);
        range.await.map_err(Error::Log)
    }

    /// Waits for the first event of `topic` at or after `from`, as `blob` reads it.
    pub(crate) async fn next(&self, topic: &Topic, from: Offset) -> Result<Event, Error> {
        self.log
            .next(&self.own, topic, from)
            .await
            .map_err(Error::Log)
    }

    /// Appends `puts` as `author`'s.
    pub(crate) async fn append(&self, author: &Principal, puts: Vec<Put>) -> Result<(), Error> {
        self.log.append(author, puts).await.map_err(Error::Log)
    }
}

impl Component {
    /// Opens `blob` of the kernel of `host`, `None` for the operator's: its store in `room`,
    /// pulling through `network`, its objects events of `log`, holding what it writes and reads
    /// for a day by `clock`'s time, swept each `collect` ([`COLLECT`] on a host).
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
        log: impl Log,
        network: impl Network,
        room: Room,
        clock: impl Clock,
        collect: Duration,
    ) -> io::Result<Component> {
        let own = host.as_ref().map_or(Principal::Operator, |host| {
            Principal::Component(Placement {
                component: Name::from_static(native::BLOB),
                host: host.clone(),
            })
        });
        let network: Arc<dyn Network> = Arc::new(network);
        let clock: Arc<dyn Clock> = Arc::new(clock);
        let (store, asked) = Store::open(room, own.clone(), network, clock, collect).await?;
        let shared = Arc::new(Shared {
            host,
            own,
            log: Arc::new(log),
            store,
            declaration: watch::Sender::new(None),
            followed: watch::Sender::new(BTreeSet::new()),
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
            shared: self.shared.clone(),
            author,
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
        f.debug_tuple("Context").field(&self.0.author).finish()
    }
}
