//! The runtime: components run, and requests delivered between them.
//!
//! A kernel does one thing: it delivers a request from a principal to the export a route binds.
//! A request is the call of one function of an interface: its values, and a [`Pipe`] for each
//! stream among them ([`Message`]). It is answered by an instance's export on this kernel, by a
//! native component ([`Handler`]), or by another kernel over the [`Wire`]. Every request is
//! admitted in one place, by the declaration: from a component, where the declaration places it
//! and routes its import to the target ([`Declaration::admits`]); from the operator, whose
//! endpoint's key is the locket's; a declaration handed to the kernel, from anyone, its signature
//! being its authority. A request is answered the `ok` of its function's `result<_, error>`, and
//! its `error` is the request's.
//!
//! A kernel is a host's ([`Kernel::host`]), which runs what the declaration places on its host,
//! each component acting as itself there; or the operator's ([`Kernel::operator`]), which runs
//! the components it is built with, routed among themselves and the natives, each acting as the
//! operator.
//!
//! # Linking a component
//!
//! A component of WebAssembly is read from the kernel's [`Store`] by its hash and linked import by
//! import. An import its world does not list is refused. A `wasi:` interface but
//! `wasi:http/handler` is the kernel's own, within the component's grants. An interface a native
//! component exports is linked by that component ([`Native::link`]), with what it holds for the
//! importer in the importer's [`State`]. Any other is linked to the target of its route
//! ([`Declaration::route`]), from the component's types alone. An imported `wasi:http/handler`
//! reaches the component a request's name belongs to ([`Declaration::named`]).
//!
//! # Instances
//!
//! A component runs as one long-lived instance, which serves its requests concurrently, its
//! memory bounded by the declaration. An export of `wasi:cli/run` is called once the instance
//! starts. A trap ends the instance: its requests in flight are answered
//! [`Error::Retry`](schema::Error::Retry), and a new instance starts after a wait that doubles
//! with each consecutive trap, up to a minute. Native code calls an export of an instance with
//! its own bindings ([`Kernel::export`]).
//!
//! # Declarations
//!
//! A kernel applies a [`Signed`] declaration that the locket's key signed, whose serial is above
//! the one it keeps, and keeps it on disk, so a kernel starts without the log. It starts each
//! component of WebAssembly it places here, stops each it no longer places, and replaces each
//! whose statement changes. It offers the declaration it applies ([`Kernel::declarations`]), what
//! it runs ([`Kernel::status`], [`Kernel::changed`]), and each line its components write to
//! standard error ([`Builder::diagnostics`]): it reads and publishes no topic.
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
use identity::{Credential, EndpointId, Host, Locket, Seed};
use schema::declaration::{Component, Declaration, Signed};
use schema::kernel::{Diagnostic, Status};
use schema::native::Request;
use schema::{Error, Hash, Name, Principal, Result};
use tokio::sync::watch;
use wasmtime::component::{Accessor, Instance};

mod bindings;
mod clock;
mod codec;
mod inner;
mod instance;
mod link;
mod message;
mod names;
mod native;
mod pipe;
mod proc;
mod runtime;
mod setting;
mod state;
#[cfg(feature = "test-utils")]
mod test;
mod web;
mod wire;

pub use clock::{Clock, SystemClock};
pub use message::{Message, Pipe};
pub use proc::{Command, Proc, Process, SystemProc};
pub use state::{Importer, State};
#[cfg(feature = "test-utils")]
pub use test::{Compiled, Output, Paused, Programs, Vendor};
pub use wire::{Inbound, Request as Head, Wire};

use inner::{Identity, Inner};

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
}

/// A native component that handles a request of its own interface: [`Handler::Request`], from
/// a principal the kernel has admitted.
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

/// The kernel's store of blobs, as the kernel reads a component's WebAssembly from it.
pub trait Store: Send + Sync + 'static {
    /// Returns the bytes of the blob `hash`, pulled from a store host where this kernel lacks
    /// it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where no store host serves it, or the store fails.
    fn read(&self, hash: Hash) -> BoxFuture<'static, Result<Bytes>>;
}

/// A function of a component's export, as the kernel names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Function<'a> {
    /// The component that exports it.
    pub(crate) component: &'a str,
    /// The interface, as a world names it.
    pub(crate) interface: &'a str,
    /// The function.
    pub(crate) name: &'a str,
}

/// A kernel, as a native component, the kernel crate and a test reach it. Clones share the
/// kernel. It does not keep the kernel running: a call before the kernel starts, or once it has
/// stopped, is answered [`Error::Retry`].
#[derive(Clone)]
pub struct Kernel(Arc<Handle>);

/// What a [`Kernel`] and its clones share.
struct Handle {
    id: EndpointId,
    /// The host the kernel is of; `None` for the operator's.
    host: Option<Name>,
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

/// The builder of a kernel.
#[must_use]
pub struct Builder {
    kernel: Kernel,
    identity: Identity,
    wire: Arc<dyn Wire>,
    directories: Directories,
    proc: Arc<dyn Proc>,
    clock: Arc<dyn Clock>,
    natives: Vec<Arc<dyn native::Linked>>,
    store: Option<Arc<dyn Store>>,
    seed: Option<u64>,
    diagnostics: Arc<dyn Fn(Diagnostic) + Send + Sync>,
    applies: inner::Applies,
    /// The stand-ins for the internet's hosts; `None` for the internet.
    #[cfg(feature = "test-utils")]
    vendors: Option<BTreeMap<String, Vendor>>,
}

impl Kernel {
    /// Returns the builder of the kernel of the host `credential` is of, which reaches the other
    /// kernels through `wire` and keeps its files in `directories`.
    pub fn host(
        credential: Credential<Host>,
        wire: impl Wire,
        directories: Directories,
    ) -> Builder {
        let host = Some(credential.names().host.clone());
        Kernel::build(Identity::Host(credential), host, wire, directories)
    }

    /// Returns the builder of the operator's kernel of the locket `locket`, whose seed is
    /// `seed`, which runs `components` and reaches the kernels of the hosts through `wire`.
    pub fn operator(
        locket: Name,
        seed: Seed<Locket>,
        components: BTreeMap<Name, Component>,
        wire: impl Wire,
        directories: Directories,
    ) -> Builder {
        let natives = schema::native::components(std::iter::empty())
            .into_iter()
            .filter(|(name, _, _)| name.as_str() != schema::native::SSH);
        let identity = Identity::operator(locket, seed, components, natives);
        Kernel::build(identity, None, wire, directories)
    }

    /// Returns the builder of the kernel `identity` states.
    fn build(
        identity: Identity,
        host: Option<Name>,
        wire: impl Wire,
        directories: Directories,
    ) -> Builder {
        let kernel = Kernel(Arc::new(Handle {
            id: wire.id(),
            host,
            inner: OnceLock::new(),
        }));
        Builder {
            kernel,
            identity,
            wire: Arc::new(wire),
            directories,
            proc: Arc::new(SystemProc),
            clock: Arc::new(SystemClock::new()),
            natives: Vec::new(),
            store: None,
            seed: None,
            diagnostics: Arc::new(drop::<Diagnostic>),
            applies: Arc::new(|_: &Arc<Declaration>| {}),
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

    /// Returns the kernel's endpoint id.
    pub fn id(&self) -> EndpointId {
        self.0.id
    }

    /// Returns the host the kernel is of; `None` for the operator's.
    pub fn host_name(&self) -> Option<&Name> {
        self.0.host.as_ref()
    }

    /// Returns the principal the component `component` of this kernel acts as.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] while the kernel is not running.
    pub fn principal(&self, component: &Name) -> Result<Principal> {
        Ok(self.inner()?.identity.principal(component))
    }

    /// Returns the declaration the kernel applies, or `None` before it has one or while it is
    /// not running.
    pub fn declaration(&self) -> Option<Arc<Declaration>> {
        self.inner().ok()?.declaration()
    }

    /// Returns the receiver of each declaration the kernel applies.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] while the kernel is not running.
    pub fn declarations(&self) -> Result<watch::Receiver<Option<Arc<Declaration>>>> {
        Ok(self.inner()?.declarations())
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

    /// Stops the kernel, as its machine powers off: each instance it runs ends, its requests in
    /// flight answered [`Error::Retry`], and it starts and delivers nothing again.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] while the kernel is not running.
    pub fn stop(&self) -> Result<()> {
        self.inner()?.stop();
        Ok(())
    }

    /// Returns what the kernel runs: nothing while it is not running.
    pub fn status(&self) -> Status {
        match self.inner() {
            Ok(inner) => inner.status(),
            Err(_) => Status {
                host: self.0.host.clone().unwrap_or(Name::from_static("operator")),
                version: identity::VERSION.to_owned(),
                serial: None,
                components: BTreeMap::new(),
            },
        }
    }

    /// Waits until what the kernel runs changes.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] while the kernel is not running.
    pub async fn changed(&self) -> Result<()> {
        let changed = self.inner()?.changed.clone();
        changed.notified().await;
        Ok(())
    }

    /// Returns the endpoint of the kernel `principal` acts from: its host's, as the declaration
    /// lists its key, or the operator's; `None` for nobody, or a host no declaration lists.
    pub fn endpoint(&self, principal: &Principal) -> Option<EndpointId> {
        self.inner().ok()?.endpoint(principal)
    }

    /// Sends `request` as the component `sender` of this kernel to `target`: on this kernel
    /// where `host` is `None`, or on the kernel of `host`. Returns the response: the `ok` of the
    /// function's `result<_, error>`.
    ///
    /// # Errors
    ///
    /// Returns the function's `error`; [`Error::Retry`] where the kernel holds no declaration or
    /// the target is unreachable, and [`Error::Reject`] where no route admits the request, or
    /// the response is not of its type.
    pub async fn request<R: Request>(
        &self,
        sender: &Name,
        host: Option<&Name>,
        target: &Name,
        request: impl Into<Message<R>>,
    ) -> Result<Message<R::Response>> {
        let inner = self.inner()?;
        let function = Function {
            component: target.as_str(),
            interface: R::INTERFACE,
            name: R::FUNCTION,
        };
        let request = request.into().encode()?;
        let response = inner.send(sender, function, host, request).await?;
        response.decode()
    }

    /// Runs `call` with the instance of the component `component` of this kernel, in the
    /// instance's loop: native code calls an export with its own bindings, in the instance's
    /// store, whose resources are [`State::table`]'s.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the instance is not running, traps or ends before `call`
    /// does.
    pub async fn export<R, F>(&self, component: &Name, call: F) -> Result<R>
    where
        R: Send + 'static,
        F: for<'a> FnOnce(&'a Accessor<State>, Instance) -> BoxFuture<'a, wasmtime::Result<R>>
            + Send
            + 'static,
    {
        self.inner()?.instance(component.as_str(), call).await
    }

    /// Sends `request` as the component `sender` of this kernel sends it through its imported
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

    /// Reads the components of WebAssembly from `store`. A kernel with no store loads no
    /// component.
    pub fn store(self, store: impl Store) -> Builder {
        Builder {
            store: Some(Arc::new(store)),
            ..self
        }
    }

    /// Seeds each component's WASI randomness from `seed`, its kernel and its name, in place of
    /// the operating system's.
    pub fn seed(self, seed: u64) -> Builder {
        Builder {
            seed: Some(seed),
            ..self
        }
    }

    /// Hands `diagnostics` each line a component writes to standard error, and the reason each
    /// instance ends; none is kept where unset.
    pub fn diagnostics(self, diagnostics: impl Fn(Diagnostic) + Send + Sync + 'static) -> Builder {
        Builder {
            diagnostics: Arc::new(diagnostics),
            ..self
        }
    }

    /// Hands `applies` each declaration the kernel applies, before it runs what the declaration
    /// places.
    pub fn applies(self, applies: impl Fn(&Arc<Declaration>) + Send + Sync + 'static) -> Builder {
        Builder {
            applies: Arc::new(applies),
            ..self
        }
    }

    /// Answers each request of a component's `wasi:http/client` its grant allows in this process:
    /// one to a host of `vendors` by its stand-in, and any other refused, in place of the
    /// internet.
    #[cfg(feature = "test-utils")]
    pub fn vendors(self, vendors: BTreeMap<String, Vendor>) -> Builder {
        Builder {
            vendors: Some(vendors),
            ..self
        }
    }

    /// Starts the kernel: answers its wire, applies the declaration it keeps, and runs what it
    /// places here.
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
            .field("kernel", &self.kernel)
            .field("directories", &self.directories)
            .field("seed", &self.seed)
            .finish_non_exhaustive()
    }
}
