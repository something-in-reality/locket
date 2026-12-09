//! The runtime: components run, and requests delivered between them.
//!
//! A kernel does one thing: it delivers a request from a principal to the export a route binds.
//! A request is the call of one function of an interface: its values, and a [`Pipe`] for each
//! stream among them ([`Message`]). It is answered by an instance's export on this host, by a
//! native component ([`Handler`]), or by another host's kernel over the [`Wire`]. Every request is
//! admitted in one place, by the declaration: from a component, where the declaration places it
//! and routes its import to the target ([`Declaration::admits`]); from the operator, whose
//! endpoint's key is the locket's; a declaration handed to the kernel, from anyone, its signature
//! being its authority.
//!
//! # Linking a component
//!
//! A component of WebAssembly is read from the host's blob [`Store`] by its hash and linked import
//! by import. An import its world in the declaration does not list is refused. A `wasi:` interface
//! but `wasi:http/handler` is the kernel's own, within the component's grants. An interface a
//! native component exports is linked by that component ([`Native::link`]), through its bindings'
//! `add_to_linker`, with what it holds for the importer in the importer's [`State`]. Any other is
//! linked to the target of its route ([`Declaration::route`]), on the host [`Declaration::host`]
//! chooses, from the component's types alone. An imported `wasi:http/handler` reaches the
//! component a request's name belongs to ([`Declaration::named`]).
//!
//! # Instances
//!
//! A component runs as one long-lived instance, which serves its requests concurrently, its
//! memory bounded by the declaration. An export of `wasi:cli/run` is called once the instance
//! starts. A trap ends the instance: its requests in flight are answered
//! [`Error::Retry`](schema::Error::Retry), and a new instance starts after a wait that doubles
//! with each consecutive trap, up to a minute. The kernel tells a watcher its events and hands a
//! consumer its messages ([`Kernel::tell`], [`Kernel::hand`]), minting the resources they carry.
//!
//! # Applying a declaration
//!
//! A kernel applies a [`Signed`] declaration that the locket's key signed, whose serial is above
//! the one it keeps, and keeps it on disk, so a host starts without the log. It starts each
//! component of WebAssembly the declaration places on its host, stops each it no longer places,
//! replaces each whose statement changes, and tells each native component.
//!
//! # Its own component
//!
//! The kernel is the native component `kernel`. Where the declaration routes its import of
//! `locket:keyvalue/store` to a native component with [`Events`], it applies each newer
//! declaration published on `locket:declaration`, publishes its [`Status`] on `locket:status` at
//! each change and every minute, and publishes each line a component writes to standard error,
//! and each reason an instance ends, on `locket:diagnostic`.
//!
//! # Examples
//!
//! A host's kernel:
//!
//! ```no_run
//! use identity::{Credential, Host};
//! use runtime::{Directories, Kernel, Wire};
//!
//! # fn run(credential: Credential<Host>, wire: impl Wire) -> std::io::Result<()> {
//! let directories = Directories {
//!     root: "/".into(),
//!     state: "/var/lib/locket".into(),
//! };
//! let running = Kernel::host(credential, wire, directories).start()?;
//! # Ok(())
//! # }
//! ```
//!
//! [`Declaration::route`]: schema::declaration::Declaration::route
//! [`Declaration::host`]: schema::declaration::Declaration::host
//! [`Declaration::named`]: schema::declaration::Declaration::named
//! [`Declaration::admits`]: schema::declaration::Declaration::admits

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, Weak};

use bytes::Bytes;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use identity::{Credential, EndpointId, Host};
use schema::declaration::{Declaration, Signed};
use schema::kernel::Status;
use schema::native::Request;
use schema::{Error, Hash, Name, Principal, Result, Topic};
use serde::Serialize;
use serde::de::DeserializeOwned;

pub mod bindings;
pub mod clock;
mod codec;
mod inner;
mod instance;
mod link;
mod message;
mod names;
mod native;
pub mod pipe;
pub mod proc;
mod runtime;
mod setting;
mod state;
#[cfg(feature = "test-utils")]
pub mod test;
mod web;
pub mod wire;

pub use clock::Clock;
pub use message::{Message, Pipe};
pub use proc::Proc;
pub use state::{Importer, State};
pub use wire::{Stream, Wire};

use inner::Inner;

/// A component implemented in native code, linked into the kernel.
pub trait Native: Send + Sync + 'static {
    /// Its name in the declaration.
    const NAME: &'static str;

    /// Defines in the importer's linker each interface of its world the importer imports, within
    /// the importer's grants, and puts in the importer's slots what its host functions reach.
    /// Defines nothing unless implemented.
    ///
    /// # Errors
    ///
    /// Returns wasmtime's error where an interface cannot be defined.
    fn link(&self, importer: &mut Importer<'_>) -> wasmtime::Result<()> {
        let _ = importer;
        Ok(())
    }

    /// Is told each declaration the kernel applies.
    fn apply(&self, declaration: &Arc<Declaration>) {
        let _ = declaration;
    }

    /// Returns its topics as a native component of the same host uses them, where it exports
    /// `locket:keyvalue/store`.
    fn events(&self) -> Option<Arc<dyn Events>> {
        None
    }
}

/// A native component that handles a request of its own interface: [`Handler::Request`], from
/// a component on this host or another, which the kernel has admitted.
pub trait Handler: Native {
    /// The request it handles.
    type Request: Request;

    /// Answers `request`, which `principal` sent.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where it may be sent again, and [`Error::Reject`] otherwise.
    fn handle(
        &self,
        principal: Principal,
        request: Message<Self::Request>,
    ) -> BoxFuture<'static, Result<Message<<Self::Request as Request>::Response>>>;
}

/// The log as a native component on the same host uses it: `locket:keyvalue`'s functions in
/// Rust. The empty key is that of a topic's events that have no key.
pub trait Events: Send + Sync + 'static {
    /// Appends an event of `topic` with `key`, which `author` publishes; a value of `None`
    /// removes the key.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the log cannot take it now, and [`Error::Reject`] where
    /// `author` is not granted to produce the topic.
    fn set(
        &self,
        author: &str,
        topic: &Topic,
        key: &str,
        value: Option<Vec<u8>>,
    ) -> BoxFuture<'static, Result<()>>;

    /// Returns the newest value of `key`, which `author` reads.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the log cannot answer now, and [`Error::Reject`] where
    /// `author` is not granted to read the topic.
    fn get(
        &self,
        author: &str,
        topic: &Topic,
        key: &str,
    ) -> BoxFuture<'static, Result<Option<Vec<u8>>>>;

    /// Yields each key's newest value, first as the topic stands and then as it changes, which
    /// `author` watches. It ends where the log cannot go on, or `author` is not granted to watch
    /// the topic.
    fn watch(&self, author: &str, topic: &Topic) -> BoxStream<'static, (String, Option<Vec<u8>>)>;
}

/// The host's blob store, as the kernel uses it: it reads a component's WebAssembly from it, and
/// hands it each stream of iroh-blobs' protocol another host's store opens.
pub trait Store: Send + Sync + 'static {
    /// Returns the bytes of the blob `hash`, pulled from a store host where this host lacks it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where no store host serves it, or the store fails.
    fn read(&self, hash: Hash) -> BoxFuture<'static, Result<Bytes>>;

    /// Serves `stream`, one request of iroh-blobs' protocol from another host's store.
    fn serve(&self, stream: Stream) -> BoxFuture<'static, ()>;
}

/// A function of a component's export, as a request names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Function<'a> {
    /// The component that exports it.
    pub component: &'a str,
    /// The interface, as a world names it.
    pub interface: &'a str,
    /// The function.
    pub name: &'a str,
}

/// A host's kernel, as a native component, the command and a test reach it. Clones share the
/// kernel. It does not keep the kernel running: a call before the kernel starts, or once it has
/// stopped, is answered [`Error::Retry`].
#[derive(Clone)]
pub struct Kernel(Arc<Handle>);

/// What a [`Kernel`] and its clones share.
struct Handle {
    id: EndpointId,
    host: Name,
    /// The kernel's state, once it starts.
    inner: OnceLock<Weak<Inner>>,
}

impl fmt::Debug for Kernel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Kernel")
            .field("host", &self.0.host)
            .field("id", &self.0.id)
            .finish_non_exhaustive()
    }
}

/// A started kernel: it runs while this, or a clone of it, is held, and stops each component it
/// runs once the last is dropped. It dereferences to its [`Kernel`].
#[derive(Debug, Clone)]
pub struct Running {
    kernel: Kernel,
    _inner: Arc<Inner>,
}

impl Deref for Running {
    type Target = Kernel;

    fn deref(&self) -> &Kernel {
        &self.kernel
    }
}

/// The directories a kernel keeps its files in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Directories {
    /// The directory the paths of a `filesystem` grant are under: `/` on a host.
    pub root: PathBuf,
    /// The directory of each component's `/state`, by the component's name; the kernel's own
    /// files, its declaration among them, are under `kernel`'s.
    pub state: PathBuf,
}

/// The builder of a host's kernel.
#[must_use]
pub struct Builder {
    kernel: Kernel,
    credential: Credential<Host>,
    wire: Arc<dyn Wire>,
    directories: Directories,
    proc: Arc<dyn Proc>,
    clock: Arc<dyn Clock>,
    natives: Vec<Arc<dyn native::Linked>>,
    store: Option<Arc<dyn Store>>,
    seed: Option<u64>,
    stderr: bool,
    /// The stand-ins for the internet's hosts; `None` for the internet.
    #[cfg(feature = "test-utils")]
    vendors: Option<BTreeMap<String, web::Vendor>>,
}

impl Kernel {
    /// Returns the builder of the kernel of the host `credential` is of, which reaches the other
    /// kernels through `wire` and keeps its files in `directories`.
    pub fn host(
        credential: Credential<Host>,
        wire: impl Wire,
        directories: Directories,
    ) -> Builder {
        let kernel = Kernel(Arc::new(Handle {
            id: wire.id(),
            host: credential.names().host.clone(),
            inner: OnceLock::new(),
        }));
        Builder {
            kernel,
            credential,
            wire: Arc::new(wire),
            directories,
            proc: Arc::new(proc::System),
            clock: Arc::new(clock::System::new()),
            natives: Vec::new(),
            store: None,
            seed: None,
            stderr: false,
            #[cfg(feature = "test-utils")]
            vendors: None,
        }
    }

    /// Returns the kernel's state, while it runs.
    fn inner(&self) -> Result<Arc<Inner>> {
        self.0
            .inner
            .get()
            .and_then(Weak::upgrade)
            .ok_or_else(|| Error::Retry("the kernel is not running".into()))
    }

    /// Returns the kernel's endpoint id on the wire.
    pub fn id(&self) -> EndpointId {
        self.0.id
    }

    /// Returns the name of the kernel's host.
    pub fn host_name(&self) -> &Name {
        &self.0.host
    }

    /// Returns the declaration the kernel applies, or `None` before it has one or while it is
    /// not running.
    pub fn declaration(&self) -> Option<Arc<Declaration>> {
        self.inner().ok()?.declaration()
    }

    /// Applies `signed` where the locket's key signed it and its serial is above the one the
    /// kernel keeps, and keeps it. The declaration kept, handed again, changes nothing.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the signature is not the locket key's, or the serial is
    /// not above the one kept.
    pub fn declare(&self, signed: Signed) -> Result<()> {
        self.inner()?.declare(signed)
    }

    /// Applies `signed` as [`Kernel::declare`] does, without keeping it: the kernel runs it
    /// until another is applied, and compares the serial of one handed later with the
    /// declaration it keeps; the declaration it keeps, applied so, is run again. The `locket`
    /// command runs its host's kernel so on a declaration it has not yet published.
    ///
    /// # Errors
    ///
    /// As [`Kernel::declare`].
    pub fn apply(&self, signed: Signed) -> Result<()> {
        self.inner()?.apply(signed)
    }

    /// Returns what the kernel runs: nothing while it is not running.
    pub fn status(&self) -> Status {
        match self.inner() {
            Ok(inner) => inner.status(),
            Err(_) => Status {
                host: self.0.host.clone(),
                version: identity::VERSION.to_owned(),
                serial: None,
                components: BTreeMap::new(),
            },
        }
    }

    /// Sends `request` from the component `sender` of this host to the component the declaration
    /// routes `sender`'s import of the request's interface to: on `host`, or on the host the
    /// declaration chooses. Returns the response.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the kernel holds no declaration or the target is
    /// unreachable, and [`Error::Reject`] where no route binds the import, the target refuses
    /// the request, or the response is not of its type.
    pub async fn request<R: Request>(
        &self,
        sender: &str,
        host: Option<&Name>,
        request: impl Into<Message<R>>,
    ) -> Result<Message<R::Response>> {
        let inner = self.inner()?;
        let target = inner.target(sender, R::INTERFACE)?;
        let function = Function {
            component: &target,
            interface: R::INTERFACE,
            name: R::FUNCTION,
        };
        let response = inner
            .send(sender, function, host, request.into().encode()?)
            .await?;
        response.decode()
    }

    /// Calls `function` with `params` from the component `sender` of this host: on `host`, or on
    /// the host the declaration chooses. Returns its results, a `result<_, error>` where the
    /// function answers one.
    ///
    /// # Errors
    ///
    /// As [`Kernel::request`], and [`Error::Reject`] where the declaration states no component
    /// `function.component`.
    pub async fn call<P: Serialize, R: DeserializeOwned>(
        &self,
        sender: &str,
        function: Function<'_>,
        host: Option<&Name>,
        params: impl Into<Message<P>>,
    ) -> Result<Message<R>> {
        let inner = self.inner()?;
        let response = inner
            .send(sender, function, host, params.into().encode()?)
            .await?;
        response.decode()
    }

    /// Tells this host's instance of `watcher` that `key` of `topic` holds `value`, or, where
    /// `value` is `None`, was removed: a call of its export `locket:keyvalue/watcher` from the
    /// component `sender` of this host, with a bucket of `topic` the kernel mints.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the instance is not running, traps or ends before it
    /// answers, and [`Error::Reject`] where the declaration does not route `sender`'s import of
    /// the interface to `watcher`.
    pub async fn tell(
        &self,
        sender: &str,
        watcher: &Name,
        topic: Topic,
        key: String,
        value: Option<Vec<u8>>,
    ) -> Result<()> {
        self.inner()?
            .tell(sender, watcher, bindings::Bucket { topic }, key, value)
            .await
    }

    /// Hands this host's instance of `consumer` `message`: a call of its export
    /// `locket:messaging/incoming-handler` from the component `sender` of this host, with the
    /// message the kernel mints. Returns `Ok(Err(why))` where the handler fails it.
    ///
    /// # Errors
    ///
    /// As [`Kernel::tell`].
    pub async fn hand(
        &self,
        sender: &str,
        consumer: &Name,
        message: bindings::Message,
    ) -> Result<std::result::Result<(), String>> {
        self.inner()?.hand(sender, consumer, message).await
    }

    /// Opens a stream of iroh-blobs' protocol to the store of the host `host`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the kernel holds no declaration or the host is
    /// unreachable, and [`Error::Reject`] where the declaration lists no such host.
    pub async fn blobs(&self, host: &Name) -> Result<Stream> {
        self.inner()?.blobs(host).await
    }

    /// Sends `request` as the component `sender` of this host sends it through its imported
    /// `wasi:http/handler`: to the component that serves its authority's name. Returns the
    /// response, or the status of a request that reaches none.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] while the kernel is not running.
    #[cfg(feature = "test-utils")]
    pub async fn http(
        &self,
        sender: &Name,
        request: http::Request<wasmtime_wasi_http::WasiBody>,
    ) -> Result<http::Response<wasmtime_wasi_http::WasiBody>> {
        let inner = self.inner()?;
        Ok(match inner.route_http(sender, request).await {
            Ok(response) => response,
            Err(error) => web::status(match error {
                wasmtime_wasi_http::Error::DestinationNotFound => http::StatusCode::NOT_FOUND,
                wasmtime_wasi_http::Error::HttpRequestUriInvalid => http::StatusCode::BAD_REQUEST,
                _ => http::StatusCode::BAD_GATEWAY,
            }),
        })
    }
}

impl Builder {
    /// Returns the kernel being built, which [`Builder::start`] starts: a native component is
    /// made with it.
    pub fn kernel(&self) -> Kernel {
        self.kernel.clone()
    }

    /// Runs the host's programs through `proc`, as the native component `proc`.
    pub fn proc(self, proc: impl Proc) -> Builder {
        Builder {
            proc: Arc::new(proc),
            ..self
        }
    }

    /// Takes the time from `clock`, which the components' WASI clocks also read.
    pub fn clock(self, clock: impl Clock) -> Builder {
        Builder {
            clock: Arc::new(clock),
            ..self
        }
    }

    /// Runs `native` as the native component it names.
    pub fn native<N: Native>(mut self, native: N) -> Builder {
        self.natives.push(Arc::new(native::Linking(native)));
        self
    }

    /// Runs `handler` as the native component it names, which handles its requests.
    pub fn handler<H: Handler>(mut self, handler: H) -> Builder {
        self.natives.push(Arc::new(native::Handling(handler)));
        self
    }

    /// Reads the components of WebAssembly from `store`, and serves it to the other hosts'
    /// stores. A kernel with no store loads no component.
    pub fn store(self, store: impl Store) -> Builder {
        Builder {
            store: Some(Arc::new(store)),
            ..self
        }
    }

    /// Seeds each component's WASI randomness from `seed`, its host and its name, in place of
    /// the operating system's.
    pub fn seed(self, seed: u64) -> Builder {
        Builder {
            seed: Some(seed),
            ..self
        }
    }

    /// Answers each request of a component's `wasi:http/client` its grant allows in this process:
    /// one to a host of `vendors` by its stand-in, and any other refused, in place of the
    /// internet.
    #[cfg(feature = "test-utils")]
    pub fn vendors(self, vendors: BTreeMap<String, web::Vendor>) -> Builder {
        Builder {
            vendors: Some(vendors),
            ..self
        }
    }

    /// Writes each line a component writes to standard error, and the reason each instance
    /// ends, to this process's standard error at once, as `<host>/<component>: <line>`.
    #[cfg(feature = "test-utils")]
    pub fn stderr(self) -> Builder {
        Builder {
            stderr: true,
            ..self
        }
    }

    /// Starts the kernel: answers its wire, and applies the declaration it keeps.
    ///
    /// # Errors
    ///
    /// Returns the error of a state directory that is not made.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime.
    pub fn start(self) -> io::Result<Running> {
        let kernel = self.kernel.clone();
        let inner = Inner::start(self)?;
        Ok(Running {
            kernel,
            _inner: inner,
        })
    }
}

impl fmt::Debug for Builder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Builder")
            .field("host", &self.kernel.0.host)
            .field("directories", &self.directories)
            .field("seed", &self.seed)
            .finish_non_exhaustive()
    }
}
