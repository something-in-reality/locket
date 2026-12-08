//! The kernel: the one native program on a host.
//!
//! A kernel does one thing: it delivers a request from a principal to the export a route binds.
//! A request is the call of one function of an interface: its values as postcard, and a [`Pipe`]
//! for each stream among them ([`Message`]). Whatever answers it is a [`Target`]: an instance's
//! export on this host, a native component, or the wire to another host's kernel.
//!
//! # Linking a component
//!
//! A component of WebAssembly is read from the host's blob store by its hash, pulled from a store
//! host where the store lacks it, and linked import by import. An import its world in the
//! declaration does not list is refused. A `wasi:` interface but `wasi:http/handler` is the
//! kernel's own, within the component's grants. An interface a native component exports is linked
//! by that component ([`Native::link`]). Any other is linked to the target of its route
//! ([`Declaration::route`]), on the host [`Declaration::host`] chooses, from the component's
//! types alone. An imported `wasi:http/handler` reaches the component a request's name belongs to
//! ([`Declaration::named`]), from the person the request's token names, where the component's
//! `access` lists them; the kernel sets the header [`locket::PRINCIPAL`].
//!
//! # Instances
//!
//! A component runs as one long-lived instance, which serves its requests concurrently, its
//! memory bounded by the declaration. An export of `wasi:cli/run` is called once the instance
//! starts. A trap ends the instance: its requests in flight are answered
//! [`Error::Retry`](locket::Error::Retry), and a new instance starts after a wait that doubles
//! with each consecutive trap, up to a minute.
//!
//! # Between kernels
//!
//! A [`Wire`] carries a request to another host's kernel, which names its principal: the sending
//! component on the host the declaration lists with the peer's key. It delivers the request where
//! the declaration admits it ([`Declaration::admits`]). A declaration handed to the kernel is
//! delivered from anyone: its signature is its authority.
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
//! use kernel::{Directories, Kernel, wire::Iroh};
//!
//! # async fn run(credential: Credential<Host>) -> Result<(), Box<dyn std::error::Error>> {
//! let wire = Iroh::bind(credential.seed().endpoint_key()).await?;
//! let directories = Directories {
//!     root: "/".into(),
//!     state: "/var/lib/locket".into(),
//! };
//! let kernel = Kernel::host(credential, wire, directories).start().await?;
//! # Ok(())
//! # }
//! ```
//!
//! [`Declaration::route`]: locket::declaration::Declaration::route
//! [`Declaration::host`]: locket::declaration::Declaration::host
//! [`Declaration::named`]: locket::declaration::Declaration::named
//! [`Declaration::admits`]: locket::declaration::Declaration::admits

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use identity::{Credential, EndpointId, Host};
use locket::declaration::{Declaration, Signed};
use locket::kernel::Status;
use locket::{Error, Placement, Principal, Result};
use wasmtime::component::{Accessor, Instance, Linker};

mod bindings;
pub mod clock;
mod codec;
mod inner;
mod instance;
mod link;
mod names;
mod pipe;
pub mod proc;
mod runtime;
pub mod setting;
mod state;
mod store;
#[cfg(feature = "test-utils")]
pub mod test;
mod web;
pub mod wire;

pub use clock::Clock;
pub use link::{Message, Pipe, Target};
pub use proc::Proc;
pub use state::State;
pub use store::Store;
pub use wire::Wire;

use inner::Inner;

/// A component implemented in native code, linked into the kernel.
pub trait Native: Send + Sync + 'static {
    /// Returns its name in the declaration.
    fn name(&self) -> &str;

    /// Defines in `linker` each interface of its world that the component at `importer` imports,
    /// within that component's grants in `declaration`. Defines nothing unless implemented: the
    /// kernel links every other import to [`Native::handle`].
    ///
    /// # Errors
    ///
    /// Returns wasmtime's error where an interface cannot be defined.
    fn link(
        &self,
        linker: &mut Linker<State>,
        importer: &Placement,
        declaration: &Declaration,
    ) -> wasmtime::Result<()> {
        let _ = (linker, importer, declaration);
        Ok(())
    }

    /// Answers `request`, which `principal` sent to one of its exports and the kernel admitted.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where it may be sent again, and [`Error::Reject`] otherwise.
    fn handle(
        &self,
        principal: Principal,
        request: Message,
    ) -> BoxFuture<'static, Result<Message, Error>>;

    /// Is told each declaration the kernel applies.
    fn apply(&self, declaration: Arc<Declaration>);

    /// Returns its topics as a native component of the same host uses them, where it exports
    /// `locket:keyvalue/store`.
    fn events(&self) -> Option<Arc<dyn Events>> {
        None
    }

    /// Is given the kernel it runs in, once, before it links, handles or applies anything.
    fn start(&self, kernel: Kernel) {
        drop(kernel);
    }
}

/// The log as a native component on the same host uses it: `locket:keyvalue`'s functions in
/// Rust. A key of `None` is a topic's events that have no key.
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
        topic: &str,
        key: Option<&str>,
        value: Option<Vec<u8>>,
    ) -> BoxFuture<'static, Result<(), Error>>;

    /// Returns the newest value of `key`, which `author` reads.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the log cannot answer now, and [`Error::Reject`] where
    /// `author` is not granted to read the topic.
    fn get(
        &self,
        author: &str,
        topic: &str,
        key: Option<&str>,
    ) -> BoxFuture<'static, Result<Option<Vec<u8>>, Error>>;

    /// Yields each key's newest value, first as the topic stands and then as it changes, which
    /// `author` watches. It ends where the log cannot go on, or `author` is not granted to watch
    /// the topic.
    fn watch(
        &self,
        author: &str,
        topic: &str,
    ) -> BoxStream<'static, (Option<String>, Option<Vec<u8>>)>;
}

impl<N: Native + ?Sized> Native for Arc<N> {
    fn name(&self) -> &str {
        (**self).name()
    }

    fn link(
        &self,
        linker: &mut Linker<State>,
        importer: &Placement,
        declaration: &Declaration,
    ) -> wasmtime::Result<()> {
        (**self).link(linker, importer, declaration)
    }

    fn handle(
        &self,
        principal: Principal,
        request: Message,
    ) -> BoxFuture<'static, Result<Message, Error>> {
        (**self).handle(principal, request)
    }

    fn apply(&self, declaration: Arc<Declaration>) {
        (**self).apply(declaration);
    }

    fn events(&self) -> Option<Arc<dyn Events>> {
        (**self).events()
    }

    fn start(&self, kernel: Kernel) {
        (**self).start(kernel);
    }
}

/// A host's kernel. Clones share the kernel. The kernel [`Builder::start`] returns, and its
/// clones, keep it running: it stops each component it runs once the last is dropped. The kernel
/// a native component is given ([`Native::start`]) does not: a call on it once the kernel has
/// stopped is answered [`Error::Retry`].
#[derive(Debug, Clone)]
pub struct Kernel {
    inner: Weak<Inner>,
    /// Held while the kernel is to keep running; `None` in the kernel a native component is given.
    _running: Option<Arc<Running>>,
    id: EndpointId,
    host: String,
}

/// A started kernel, stopped when dropped.
#[derive(Debug)]
struct Running(Arc<Inner>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// The directories a kernel keeps its files in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Directories {
    /// The directory the paths of a `filesystem` grant are under: `/` on a host.
    pub root: PathBuf,
    /// The directory of each component's `/state`, by the component's name; the kernel's own
    /// files, its declaration and its store, are under `kernel`'s.
    pub state: PathBuf,
}

/// The builder of a [`Kernel`].
#[must_use]
pub struct Builder {
    credential: Credential<Host>,
    wire: Arc<dyn Wire>,
    directories: Directories,
    proc: Arc<dyn Proc>,
    clock: Arc<dyn Clock>,
    natives: Vec<Arc<dyn Native>>,
    seed: Option<u64>,
    release: Option<PathBuf>,
    /// The bytes free in a store in memory; `None` for a store on disk.
    memory: Option<u64>,
    /// How often the store's collector sweeps.
    collect: Duration,
    stderr: bool,
    /// The stand-ins for the internet's hosts; `None` for the internet.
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
        Builder {
            credential,
            wire: Arc::new(wire),
            directories,
            proc: Arc::new(proc::System),
            clock: Arc::new(clock::System::new()),
            natives: Vec::new(),
            seed: None,
            release: None,
            memory: None,
            collect: store::COLLECT,
            stderr: false,
            vendors: None,
        }
    }

    /// Returns the kernel that `inner` is, which does not keep it running.
    fn given(inner: &Arc<Inner>) -> Kernel {
        Kernel {
            inner: Arc::downgrade(inner),
            _running: None,
            id: inner.id(),
            host: inner.host.clone(),
        }
    }

    /// Returns the kernel's state, while it runs.
    fn inner(&self) -> Result<Arc<Inner>, Error> {
        self.inner
            .upgrade()
            .ok_or_else(|| Error::Retry("kernel stopped".into()))
    }

    /// Returns the kernel's endpoint id on the wire.
    pub fn id(&self) -> EndpointId {
        self.id
    }

    /// Returns the declaration the kernel applies, or `None` before it has one or once it has
    /// stopped.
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
    pub fn declare(&self, signed: Signed) -> Result<(), Error> {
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
    pub fn apply(&self, signed: Signed) -> Result<(), Error> {
        self.inner()?.apply(signed)
    }

    /// Returns what the kernel runs: nothing once it has stopped.
    pub fn status(&self) -> Status {
        match self.inner() {
            Ok(inner) => inner.status(),
            Err(_) => Status {
                host: self.host.clone(),
                version: identity::VERSION.to_owned(),
                serial: None,
                components: Default::default(),
            },
        }
    }

    /// Returns the host's blob store.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] once the kernel has stopped.
    pub fn store(&self) -> Result<Store, Error> {
        Ok(self.inner()?.store.clone())
    }

    /// Returns the export `interface` of the component `component`, as the native component
    /// `sender` of this host reaches it: on `host`, or on the host the declaration chooses for a
    /// request from this one. A native component's export is answered by its
    /// [`handle`](Native::handle), whatever the function.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the kernel holds no declaration, and [`Error::Reject`] where
    /// it states no such component.
    pub fn export(
        &self,
        sender: &str,
        component: &str,
        interface: &str,
        host: Option<&str>,
    ) -> Result<Arc<dyn Target>, Error> {
        self.inner()?.export(sender, component, interface, host)
    }

    /// Runs `f` in the store of this host's instance of `component`, to call an export through
    /// generated bindings, and returns what it returns.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the instance is not running or ends before `f` does, and
    /// [`Error::Reject`] with `f`'s error.
    pub async fn with<R, F>(&self, component: &str, f: F) -> Result<R, Error>
    where
        R: Send + 'static,
        F: for<'a> FnOnce(&'a Accessor<State>, &'a Instance) -> BoxFuture<'a, wasmtime::Result<R>>
            + Send
            + 'static,
    {
        self.inner()?.with(component, f).await
    }
}

impl Builder {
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
    pub fn native(mut self, native: impl Native) -> Builder {
        self.natives.push(Arc::new(native));
        self
    }

    /// Seeds each component's WASI randomness from `seed`, its host and its name, in place of
    /// the operating system's.
    pub fn seed(self, seed: u64) -> Builder {
        Builder {
            seed: Some(seed),
            ..self
        }
    }

    /// Adds the components of the release in `dir`, each `<name>/component.wasm`, to the store
    /// as the kernel starts, and keeps them in place of an earlier release's.
    pub fn release(self, dir: impl Into<PathBuf>) -> Builder {
        Builder {
            release: Some(dir.into()),
            ..self
        }
    }

    /// Keeps the store in memory in place of the state directory, with no bound on what it
    /// pulls.
    #[cfg(feature = "test-utils")]
    pub fn memory(self) -> Builder {
        self.free(u64::MAX)
    }

    /// Keeps the store in memory in place of the state directory, with `bytes` free: a pull that
    /// needs more is refused.
    #[cfg(feature = "test-utils")]
    pub fn free(self, bytes: u64) -> Builder {
        Builder {
            memory: Some(bytes),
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

    /// Sweeps the store's collector each `every`, in place of each hour.
    #[cfg(feature = "test-utils")]
    pub fn collect(self, every: Duration) -> Builder {
        Builder {
            collect: every,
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

    /// Starts the kernel: opens its store, answers its wire, and applies the declaration it
    /// keeps.
    ///
    /// # Errors
    ///
    /// Returns the error of a store, a state directory or a release that does not open.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime.
    pub async fn start(self) -> io::Result<Kernel> {
        let inner = Inner::start(self).await?;
        Ok(Kernel {
            _running: Some(Arc::new(Running(inner.clone()))),
            ..Kernel::given(&inner)
        })
    }
}

impl std::fmt::Debug for Builder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Builder")
            .field("host", &self.credential.names().host)
            .field("directories", &self.directories)
            .field("seed", &self.seed)
            .finish_non_exhaustive()
    }
}
