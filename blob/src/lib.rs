//! The native component `blob`: the host's store of blobs on iroh-blobs, which the kernel loads
//! components from ([`kernel::Store`]), served to components through `locket:blobstore`.
//!
//! A container is a topic of the log, and an object an event of it: the key is the object's name,
//! the value the postcard of an [`Object`](locket::blob::Object), the blob the name is bound to.
//! Writing an object adds its content to the host's store as it streams and, where it ends whole
//! and its future resolves `ok`, appends the event with the writer as its author. Reading one
//! streams the blob, pulled first from the host of the event's author and then from the store
//! hosts where this host lacks it. Removing, copying and moving objects append events and move no
//! bytes. An object's media type is its name's, as a file's is.
//!
//! A component reaches only the containers its grant states: `Read`, or `Write`, which also reads.
//!
//! Every host holds what it wrote, read or pulled for a day, and the components of its kernel's
//! release. A store host keeps, beside that, the blobs the newest objects of every container the
//! declaration grants name, and the newest declaration's components: it follows each container
//! and pulls each blob an event names from the host of the event's author. Before each sweep of
//! iroh-blobs' collector it reads what the log names, and the collector deletes the rest.
//!
//! # Examples
//!
//! A host's `blob`, its store on disk:
//!
//! ```no_run
//! use kernel::Kernel;
//!
//! # async fn run(builder: kernel::Builder, log: log::Log) -> std::io::Result<()> {
//! let room = blob::Room::Disk("/var/lib/locket/blob".into());
//! let clock = kernel::clock::System::new();
//! let blob = blob::Component::open(builder.kernel(), log, room, clock, blob::COLLECT).await?;
//! let running = builder.native(blob.clone()).store(blob).start()?;
//! # Ok(())
//! # }
//! ```

use std::collections::BTreeSet;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::future::BoxFuture;
use kernel::{Clock, Importer, Kernel, Native};
use locket::declaration::Declaration;
use locket::{Hash, Name, Topic, native};
use log::Log;
use tokio::sync::watch;
use tokio_util::task::AbortOnDropHandle;

use objects::Objects;
use store::Store;

pub use error::Error;
pub use store::{COLLECT, Room};

mod error;
mod keep;
mod link;
mod objects;
mod store;
mod streams;

/// The native component `blob` on one host. Clones share the component.
#[derive(Debug, Clone)]
pub struct Component {
    shared: Arc<Shared>,
    /// Its tasks: the answers to the collector's questions, and the following of containers on a
    /// store host; aborted once the last clone is dropped.
    _tasks: Arc<[AbortOnDropHandle<()>; 2]>,
}

/// What a [`Component`], its tasks and the objects of each of its importers share.
#[derive(Debug)]
pub(crate) struct Shared {
    /// The kernel it runs in.
    pub(crate) kernel: Kernel,
    /// The log, as this host reaches it.
    pub(crate) log: Log,
    /// The host's store.
    pub(crate) store: Store,
    /// The containers this host follows: every one the declaration grants on a store host, and
    /// none elsewhere.
    followed: watch::Sender<BTreeSet<Topic>>,
}

impl Shared {
    /// Returns the hosts to pull a blob from: the host `first` where named, then each store host
    /// of the newest declaration.
    pub(crate) fn providers(&self, first: Option<&str>) -> Vec<Name> {
        let declaration = self.kernel.declaration();
        declaration.map_or_else(Vec::new, |declaration| {
            objects::providers(&declaration, first)
        })
    }
}

impl Component {
    /// Opens `blob` on the host of `kernel`, whose objects are events of `log`: its store in
    /// `room`, holding what it writes and reads for a day by `clock`'s time, swept each
    /// `collect` ([`COLLECT`] on a host).
    ///
    /// # Errors
    ///
    /// Returns iroh-blobs' error where the store on disk does not open.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime.
    pub async fn open(
        kernel: Kernel,
        log: Log,
        room: Room,
        clock: impl Clock,
        collect: Duration,
    ) -> io::Result<Component> {
        let (store, asked) = Store::open(room, kernel.clone(), Arc::new(clock), collect).await?;
        let shared = Arc::new(Shared {
            kernel,
            log,
            store,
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

    /// Adds each component of the release in `dir`, `<name>/component.wasm`, held in place of an
    /// earlier release's.
    ///
    /// # Errors
    ///
    /// Returns the error of a file that does not read, or of the store.
    pub async fn release(&self, dir: &Path) -> io::Result<()> {
        self.shared.store.release(dir).await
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

impl Native for Component {
    const NAME: &'static str = native::BLOB;

    fn link(&self, importer: &mut Importer<'_>) -> wasmtime::Result<()> {
        let objects = Objects {
            shared: self.shared.clone(),
            author: importer.placement.component.to_string(),
            grants: Arc::new(importer.component.grants.containers.clone()),
        };
        link::define(importer, objects)
    }

    fn apply(&self, declaration: &Arc<Declaration>) {
        let followed = keep::followed(declaration, self.shared.kernel.host_name());
        self.shared.followed.send_if_modified(|held| {
            let changed = *held != followed;
            *held = followed;
            changed
        });
    }
}

impl kernel::Store for Component {
    fn read(&self, hash: Hash) -> BoxFuture<'static, locket::Result<Bytes>> {
        let shared = self.shared.clone();
        Box::pin(async move {
            let declaration = shared.kernel.declaration().ok_or(Error::Undeclared)?;
            let providers = objects::providers(&declaration, None);
            Ok(shared.store.bytes(hash, &providers).await?)
        })
    }

    fn serve(&self, stream: kernel::Stream) -> BoxFuture<'static, ()> {
        let shared = self.shared.clone();
        Box::pin(async move { shared.store.serve(stream).await })
    }
}
