//! The native component `object`: a host's objects on `object_store`, served to components
//! through `locket:blobstore` ([`add_to_linker`]).
//!
//! A container is a topic of the log, and an object an event of it: the key is the object's name,
//! the value the postcard of an [`Object`], its content's hash and size. The content is kept by
//! its hash ([`Object::key`]) in the store of each host of the role `object`: its disk, under the
//! kernel's state, or the vendor's bucket the declaration states for it
//! ([`Host::objects`](schema::declaration::Host::objects)), reached with a token of its own
//! exchanged at the vendor.
//!
//! Writing an object keeps its content as it streams and, where it ends whole and its future
//! resolves `ok`, appends the event with the writer as its author. Reading one streams its
//! content, verified against its hash where it is read whole. A host of the role `object` reads
//! and writes its own store; any other reads and writes through `object` of a host of that role,
//! as the requests [`Read`](schema::object::Read) and [`Write`](schema::object::Write) the kernel
//! delivers, and keeps nothing. Removing, copying and moving objects append events and move no
//! bytes.
//!
//! A component reaches only the containers its grant states: `Read`, or `Write`, which also reads.
//!
//! A host of the role `object` keeps what the log names: at each declaration and each
//! `COLLECT`, the content any event the log holds of a container the declaration grants names,
//! fetched from another host of the role where it lacks it, and nothing else once no event has
//! named it for `HELD` of the kernel's clock, seven days: content written and not yet named, or
//! named only by events the log no longer holds.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use log::Log;
use net::Message;
use object_store::ObjectStore;
use object_store::local::LocalFileSystem;
use object_store::memory::InMemory;
use schema::declaration::{Declaration, Mode, Objects as Bucket};
use schema::native::Request as _;
use schema::object::{Object, Read, Write};
use schema::{Name, Principal, TopicName};
use tokio::sync::watch;
use tokio_util::task::AbortOnDropHandle;

use objects::Objects;

pub use error::Error;
pub use link::{View, add_to_linker};

mod bucket;
mod content;
mod error;
mod keep;
mod link;
mod objects;
mod streams;

/// How often a host of the role `object` brings its store to what the log names.
pub(crate) const COLLECT: Duration = Duration::from_hours(1);

/// How long content no event names is kept: seven days.
pub(crate) const HELD: Duration = Duration::from_hours(7 * 24);

/// Where a host keeps its objects where the declaration states no bucket for it.
#[derive(Debug, Clone)]
pub enum Room {
    /// On disk, in the directory.
    Disk(PathBuf),
    /// In memory, in the store, which its clones share.
    Memory(InMemory),
}

/// What `object` needs of its kernel: its clock, a request to `object` of another host, a token
/// of its own, and a request to the internet, sent as the kernel sends every request to it.
pub trait Kernel: Send + Sync + 'static {
    /// Returns the time of the kernel's monotonic clock: tokio's time since the kernel started,
    /// which `object`'s timers wait on.
    fn now(&self) -> Duration;

    /// Sends `request` to its host on the internet through the kernel's sender, and returns the
    /// response.
    ///
    /// # Errors
    ///
    /// Returns the sender's error where the request is not answered.
    fn send(
        &self,
        request: http::Request<wasmtime_wasi_http::WasiBody>,
    ) -> BoxFuture<
        'static,
        Result<http::Response<wasmtime_wasi_http::WasiBody>, wasmtime_wasi_http::Error>,
    >;

    /// Sends `message`, the call of `function` of `locket:object/object`, to `object` of `host`,
    /// and returns the response.
    ///
    /// # Errors
    ///
    /// Returns the handler's error, and [`schema::Error::Retry`] where `host` is not reached.
    fn request(
        &self,
        host: &Name,
        function: &'static str,
        message: Message,
    ) -> BoxFuture<'static, schema::Result<Message>>;

    /// Returns an OIDC ID token of this kernel's `object` for `audience`, or why none is issued.
    fn token(&self, audience: &str) -> schema::Result<String>;
}

/// The native component `object` of one kernel. Clones share the component.
#[derive(Debug, Clone)]
pub struct Component {
    shared: Arc<Shared>,
    /// Its task: the keeping of what the log names on a host of the role `object`; aborted once
    /// the last clone is dropped.
    _keep: Arc<AbortOnDropHandle<()>>,
}

/// The store a host keeps its objects in, and the bucket it was made for; `None` for its room.
struct Held {
    bucket: Option<Bucket>,
    store: Arc<dyn ObjectStore>,
}

/// What a [`Component`], its task and the objects of each of its importers share.
pub(crate) struct Shared {
    /// The host of its kernel; `None` for the operator's.
    host: Option<Name>,
    /// The log, as `object` of the host, or the operator, reaches it.
    log: Log,
    /// Where it keeps objects where the declaration states no bucket.
    room: Room,
    kernel: Arc<dyn Kernel>,
    /// The declaration the kernel applies.
    declaration: watch::Sender<Option<Arc<Declaration>>>,
    held: Mutex<Held>,
    /// The writes staged so far, which name each staging key.
    staged: AtomicU64,
}

impl fmt::Debug for Shared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shared")
            .field("host", &self.host)
            .field("room", &self.room)
            .finish_non_exhaustive()
    }
}

/// Returns the guard of `mutex`, whose state every holder leaves whole.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Returns the store of `room`.
///
/// # Errors
///
/// Returns the store's error where its directory is not made.
fn roomed(room: &Room) -> object_store::Result<Arc<dyn ObjectStore>> {
    Ok(match room {
        Room::Disk(directory) => {
            std::fs::create_dir_all(directory).map_err(|error| object_store::Error::Generic {
                store: "LocalFileSystem",
                source: Box::new(error),
            })?;
            Arc::new(LocalFileSystem::new_with_prefix(directory)?)
        }
        Room::Memory(store) => Arc::new(store.clone()),
    })
}

impl Shared {
    /// Returns the declaration the kernel applies.
    pub(crate) fn declaration(&self) -> Option<Arc<Declaration>> {
        self.declaration.borrow().clone()
    }

    /// Returns the store this host keeps its objects in.
    pub(crate) fn store(&self) -> Arc<dyn ObjectStore> {
        lock(&self.held).store.clone()
    }

    /// Returns whether this host is of the role `object`.
    pub(crate) fn keeper(&self) -> bool {
        let (Some(host), Some(declaration)) = (&self.host, self.declaration()) else {
            return false;
        };
        declaration.objects.contains(host)
    }

    /// Returns each host of the role `object` but this one, in the declaration's order.
    pub(crate) fn others(&self) -> Vec<Name> {
        let Some(declaration) = self.declaration() else {
            return Vec::new();
        };
        let others = declaration.objects.iter();
        others
            .filter(|host| Some(*host) != self.host.as_ref())
            .cloned()
            .collect()
    }
}

impl Component {
    /// Returns `object` of the kernel of `host`, `None` for the operator's: its objects events of
    /// `log`, whose author is its own principal, kept in `room` where the declaration states no
    /// bucket for its host, and reaching another host's `object` and its own tokens through
    /// `kernel`.
    ///
    /// # Errors
    ///
    /// Returns the error of making `room`'s directory.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime.
    pub fn open(
        host: Option<Name>,
        log: Log,
        room: Room,
        kernel: impl Kernel,
    ) -> io::Result<Component> {
        let store = roomed(&room).map_err(io::Error::other)?;
        let shared = Arc::new(Shared {
            host,
            log,
            room,
            kernel: Arc::new(kernel),
            declaration: watch::Sender::new(None),
            held: Mutex::new(Held {
                bucket: None,
                store,
            }),
            staged: AtomicU64::new(0),
        });
        let declarations = shared.declaration.subscribe();
        let keep = tokio::spawn(keep::keep(Arc::downgrade(&shared), declarations));
        Ok(Component {
            shared,
            _keep: Arc::new(AbortOnDropHandle::new(keep)),
        })
    }

    /// Brings the component to `declaration`: the hosts of the role `object`, and the store of
    /// this host, its bucket where the declaration states one.
    pub fn apply(&self, declaration: &Arc<Declaration>) {
        let stated = self.shared.host.as_ref().and_then(|host| {
            let host = declaration.hosts.get(host)?;
            host.objects.clone()
        });
        let mut held = lock(&self.shared.held);
        if held.bucket != stated {
            let store = match &stated {
                Some(stated) => bucket::store(stated, self.shared.kernel.clone()),
                None => roomed(&self.shared.room),
            };
            match store {
                Ok(store) => {
                    *held = Held {
                        bucket: stated,
                        store,
                    };
                }
                Err(error) => {
                    tracing::warn!("objects' store not made: {}", schema::Report::new(&error));
                }
            }
        }
        drop(held);
        self.shared
            .declaration
            .send_replace(Some(declaration.clone()));
    }

    /// Returns the context of an importer that acts as `author`, granted `containers`: what
    /// [`add_to_linker`]'s host functions reach.
    #[must_use]
    pub fn context(&self, author: Principal, containers: BTreeMap<TopicName, Mode>) -> Context {
        Context(Objects {
            log: self.shared.log.by(author),
            shared: self.shared.clone(),
            grants: Arc::new(containers),
        })
    }

    /// Answers `message`, the call of `function` of `locket:object/object`, which the kernel
    /// admits by the declaration.
    ///
    /// # Errors
    ///
    /// Returns [`schema::Error::Reject`] where this host is not of the role `object`, or the request is none of the interface's;
    /// [`schema::Error::Retry`] where the content is not held here yet, or the store fails.
    pub async fn handle(&self, function: &str, message: Message) -> schema::Result<Message> {
        if !self.shared.keeper() {
            return Err(schema::Error::Reject(
                "this host is not of the role `object`".into(),
            ));
        }
        match function {
            Read::FUNCTION => {
                let read: Read = schema::decode(&message.value)?;
                let hash = read.hash.parse()?;
                let length = (read.end.saturating_add(1)).saturating_sub(read.start);
                let object = Object { hash, size: 0 };
                let chunks = self.shared.local(&object, (read.start, length)).await;
                let Some(chunks) = chunks? else {
                    return Err(schema::Error::Retry(format!(
                        "content {hash} is not held here"
                    )));
                };
                let pipe: BoxStream<'static, schema::Result<Bytes>> =
                    Box::pin(chunks.map(|chunk| {
                        chunk.map_err(|error| schema::Error::Retry(error.to_string()))
                    }));
                Ok(Message {
                    value: schema::encode(&()),
                    streams: vec![pipe],
                })
            }
            Write::FUNCTION => {
                let _: Write = schema::decode(&message.value)?;
                let Some(pipe) = message.streams.into_iter().next() else {
                    return Err(schema::Error::Reject("a write carries a stream".into()));
                };
                let content = pipe.map(|chunk| chunk.map_err(io::Error::other)).boxed();
                let object = self.shared.keep(content).await?;
                Ok(Message::from(schema::encode(&(
                    object.hash.to_string(),
                    object.size,
                ))))
            }
            function => Err(schema::Error::Reject(format!(
                "`object` handles no `{function}`"
            ))),
        }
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
