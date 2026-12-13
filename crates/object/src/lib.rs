//! The native component `object`, which stores a host's objects with `object_store` and serves
//! them to components through `locket:blobstore` ([`add_to_linker`]).
//!
//! A container is a topic of the log, and an object is an event in that topic. The event's key is
//! the object's name, and its value is the postcard encoding of an [`Object`], which contains the
//! content's hash and size. The content is stored by its hash ([`Object::key`]) in the store of
//! each host with the role `object`. That store is the host's disk, under the kernel's state, or
//! the vendor bucket that the declaration configures for the host
//! ([`Host::objects`](schema::declaration::Host::objects)), accessed with the host's own token
//! exchanged at the vendor.
//!
//! Writing an object stores its content as it streams. If the stream ends complete and the
//! write's future resolves `ok`, the event is appended with the writer as its author. Reading an
//! object streams its content, verified against its hash if the whole object is read. A host with
//! the role `object` reads and writes its own store. Any other host stores nothing, and reads and
//! writes through `object` on a host with that role, as the requests
//! [`Read`](schema::object::Read) and [`Write`](schema::object::Write) that the kernel delivers.
//! Removing, copying and moving objects append events and do not move any bytes.
//!
//! A component can access only the containers listed in its grant: `Read`, or `Write`, which
//! also allows reading.
//!
//! A host with the role `object` keeps the content that the log refers to. At each declaration
//! and every `COLLECT`, it keeps the content named by any event in the log for a container that
//! the declaration grants, and fetches that content from another host with the role if it is
//! missing. It deletes all other content once no event has named it for `HELD` (seven days) of
//! the kernel's clock: content that was written but not yet named, or that is named only by
//! events the log no longer contains.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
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
use parking_lot::Mutex;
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

/// How often a host with the role `object` reconciles its store with the content the log names.
pub(crate) const COLLECT: Duration = Duration::from_hours(1);

/// How long content that no event names is kept: seven days.
pub(crate) const HELD: Duration = Duration::from_hours(7 * 24);

/// Where a host stores its objects if the declaration configures no bucket for it.
#[derive(Debug, Clone)]
pub enum Room {
    /// On disk, in the directory.
    Disk(PathBuf),
    /// In memory, in the given store, which is shared by its clones.
    Memory(InMemory),
}

/// The services `object` requires from its kernel: a clock, requests to `object` on another
/// host, its own tokens, and requests to the internet, sent the same way the kernel sends every
/// internet request.
pub trait Kernel: Send + Sync + 'static {
    /// Returns the time of the kernel's monotonic clock, which is tokio's time since the kernel
    /// started. `object`'s timers wait on this clock.
    fn now(&self) -> Duration;

    /// Sends `request` to its host on the internet through the kernel's sender, and returns the
    /// response.
    ///
    /// # Errors
    ///
    /// Returns the sender's error if the request receives no response.
    fn send(
        &self,
        request: http::Request<wasmtime_wasi_http::WasiBody>,
    ) -> BoxFuture<
        'static,
        Result<http::Response<wasmtime_wasi_http::WasiBody>, wasmtime_wasi_http::Error>,
    >;

    /// Sends `message`, a call of `function` of `locket:object/object`, to `object` on `host`,
    /// and returns the response.
    ///
    /// # Errors
    ///
    /// Returns the handler's error, or [`schema::Error::Retry`] if `host` cannot be reached.
    fn request(
        &self,
        host: &Name,
        function: &'static str,
        message: Message,
    ) -> BoxFuture<'static, schema::Result<Message>>;

    /// Returns an OIDC ID token for this kernel's `object` with the audience `audience`, or an
    /// error that explains why no token was issued.
    fn token(&self, audience: &str) -> schema::Result<String>;
}

/// The native component `object` of one kernel. Clones share the same component.
#[derive(Debug, Clone)]
pub struct Component {
    shared: Arc<Shared>,
    /// The task that keeps the content the log names on a host with the role `object`. It is
    /// aborted when the last clone is dropped.
    _keep: Arc<AbortOnDropHandle<()>>,
}

/// The store in which a host keeps its objects, and the bucket the store was created for, or
/// `None` if the store is the host's [`Room`].
struct Held {
    bucket: Option<Bucket>,
    store: Arc<dyn ObjectStore>,
}

/// The state shared by a [`Component`], its task, and the objects of each of its importers.
pub(crate) struct Shared {
    /// The host of the kernel, or `None` for the operator's kernel.
    host: Option<Name>,
    /// The log, as accessed by `object` on the host or by the operator.
    log: Log,
    /// Where objects are stored if the declaration configures no bucket.
    room: Room,
    kernel: Arc<dyn Kernel>,
    /// The declaration the kernel applies.
    declaration: watch::Sender<Option<Arc<Declaration>>>,
    held: Mutex<Held>,
    /// The number of writes staged so far, used to name each staging key.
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

/// Returns the store of `room`.
///
/// # Errors
///
/// Returns the store's error if its directory cannot be created.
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

    /// Returns the store in which this host keeps its objects.
    pub(crate) fn store(&self) -> Arc<dyn ObjectStore> {
        self.held.lock().store.clone()
    }

    /// Returns whether this host has the role `object`.
    pub(crate) fn keeper(&self) -> bool {
        let (Some(host), Some(declaration)) = (&self.host, self.declaration()) else {
            return false;
        };
        declaration.objects.contains(host)
    }

    /// Returns each host with the role `object` other than this one, in the declaration's order.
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
    /// Returns the `object` component of the kernel of `host`, or of the operator's kernel if
    /// `host` is `None`. Its objects are events of `log` authored by the component's own
    /// principal, stored in `room` if the declaration configures no bucket for the host. It
    /// reaches `object` on other hosts, and obtains its own tokens, through `kernel`.
    ///
    /// # Errors
    ///
    /// Returns the error from creating `room`'s directory.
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

    /// Updates the component to `declaration`: the hosts with the role `object`, and this host's
    /// store, which is its bucket if the declaration configures one.
    pub fn apply(&self, declaration: &Arc<Declaration>) {
        let stated = self.shared.host.as_ref().and_then(|host| {
            let host = declaration.hosts.get(host)?;
            host.objects.clone()
        });
        let mut held = self.shared.held.lock();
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
                    tracing::warn!(
                        "failed to create the object store: {}",
                        schema::Report::new(&error)
                    );
                }
            }
        }
        drop(held);
        self.shared
            .declaration
            .send_replace(Some(declaration.clone()));
    }

    /// Returns the context of an importer that acts as `author` and is granted `containers`. The
    /// host functions of [`add_to_linker`] operate on this context.
    #[must_use]
    pub fn context(&self, author: Principal, containers: BTreeMap<TopicName, Mode>) -> Context {
        Context(Objects {
            log: self.shared.log.by(author),
            shared: self.shared.clone(),
            grants: Arc::new(containers),
        })
    }

    /// Handles `message`, a call of `function` of `locket:object/object` that the kernel has
    /// admitted according to the declaration.
    ///
    /// # Errors
    ///
    /// Returns [`schema::Error::Reject`] if this host does not have the role `object`, or if the
    /// request is not a function of the interface. Returns [`schema::Error::Retry`] if the
    /// content is not stored here yet, or if the store fails.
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
                        "content {hash} is not stored here"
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
                    return Err(schema::Error::Reject(
                        "expected a stream with the write".into(),
                    ));
                };
                let content = pipe.map(|chunk| chunk.map_err(io::Error::other)).boxed();
                let object = self.shared.keep(content).await?;
                Ok(Message::from(schema::encode(&(
                    object.hash.to_string(),
                    object.size,
                ))))
            }
            function => Err(schema::Error::Reject(format!(
                "`object` has no function `{function}`"
            ))),
        }
    }
}

/// The state that an importer's host functions operate on: the containers listed in its grant,
/// read and written as its principal.
#[derive(Clone)]
pub struct Context(pub(crate) Objects);

impl fmt::Debug for Context {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Context").field(self.0.log.author()).finish()
    }
}
