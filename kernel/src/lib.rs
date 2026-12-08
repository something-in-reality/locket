//! The kernel: the one native program on a host.
//!
//! A kernel does one thing: it delivers a request from a principal to a named export, where the
//! newest [`Declaration`] admits it ([`Declaration::admits`]). It is itself the native component
//! [`native::KERNEL`](locket::native::KERNEL): it reads the declaration, and publishes its
//! [`Status`] and each line a component writes to standard error as a
//! [`Diagnostic`](locket::kernel::Diagnostic), as any component does, through the routes of its
//! world.
//!
//! # The floor
//!
//! A kernel reaches outside itself through three traits, so a whole locket runs in one process
//! under fakes (the module `test`, behind the feature `test-utils`):
//!
//! | Trait | Reaches | Real | Test |
//! |---|---|---|---|
//! | [`Wire`] | The other kernels | [`wire::Iroh`]: irpc and streams over iroh | `test::Network` |
//! | [`Proc`] | The host's programs | [`proc::System`]: `tokio::process` | `test::Programs` |
//! | [`Clock`] | The time | [`clock::System`] | `test::Paused`: tokio's paused clock |
//!
//! Its files are under the [`Directories`] it is built with: its own under the state directory
//! of the component `kernel`.
//!
//! # Applying a declaration
//!
//! A kernel applies a [`Signed`] declaration that the locket's key signed, whose serial is above
//! the one it applies. It reads the newest from `locket:declaration` as a reader, takes one from
//! any peer that sends [`Declare`](locket::kernel::Declare), and keeps the newest on disk, so a
//! host starts without the log. Before it holds one it admits nothing but a declaration.
//!
//! For each component of WebAssembly the declaration places on its host, the kernel reads the
//! component's blob from the host's store, pulled from a store host where the store lacks it;
//! links it; and runs it. It stops a component the declaration drops, and replaces one whose
//! statement changes.
//!
//! # The store
//!
//! Every kernel holds a store of blobs, iroh-blobs' own, which it serves to its components as
//! `locket:blob/store` and to the declaration's hosts as iroh-blobs' protocol, pull only. On a
//! store host ([`Declaration::stores`]) it keeps each blob `log` names; elsewhere it keeps what
//! it added or read for a day, and the components of its release.
//!
//! # Linking a component
//!
//! An import `<ns>:<pkg>/<client|producer|reader|consumer>@<version>` is linked to `send`, which
//! resolves [`Declaration::route`] and [`Declaration::host`] and delivers on this host or over
//! the wire, with the import. The receiving kernel names the principal and checks
//! [`Declaration::admits`], and nothing else. WASI reaches what the component's
//! [`Grants`](locket::declaration::Grants) name; `wasi:config/store` carries its settings and
//! [`locket::setting`]'s; `locket:proc/proc` runs the programs its grant names through [`Proc`].
//! An imported `wasi:http/handler` is routed by name ([`Declaration::named`]), after the kernel
//! verifies the person's token against the declaration's issuer and checks
//! [`Declaration::opens`].
//!
//! # Native components
//!
//! A native component is code linked into the kernel. It handles a package with a [`Handler`]
//! ([`Kernel::register`]), sends as itself with a [`Native`] ([`Kernel::native`]), and serves a
//! protocol of its own on the kernel's endpoint ([`Builder::serve`]), whose each stream the kernel
//! admits as a request on the protocol's package.
//!
//! # Instances
//!
//! A component runs as one long-lived instance, which serves its requests concurrently, its
//! memory bounded by the declaration. An export of `wasi:cli/run` is called once the instance
//! starts. A trap ends the instance: its requests in flight get
//! [`Error::Retry`](locket::Error::Retry), and a new instance starts after a wait that doubles
//! with each consecutive trap, up to a minute.
//!
//! # Principals
//!
//! The wire names the peer; the declaration's [`Host::id`](locket::declaration::Host::id) names
//! its host, and the sender names its component: [`Principal::Component`]. A peer the
//! declaration does not list is [`Principal::Anonymous`]. A person is named by a token of the
//! declaration's issuer.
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

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Weak};

use identity::{Credential, EndpointId, Host};
use locket::declaration::{Declaration, Signed};
use locket::kernel::Status;
use locket::{Error, Import, Interface, Result};

mod blob;
mod bindings;
pub mod clock;
mod handler;
mod inner;
mod instance;
mod names;
pub mod proc;
mod protocol;
mod runtime;
pub mod setting;
mod state;
mod store;
mod streams;
#[cfg(feature = "test-utils")]
pub mod test;
mod web;
pub mod wire;

pub use clock::Clock;
pub use handler::Handler;
pub use proc::Proc;
pub use protocol::Protocol;
pub use wire::{Stream, Wire};

use inner::{As, Inner};

/// A host's kernel. Clones share the kernel, which stops each component it runs once the last
/// is dropped.
#[derive(Debug, Clone)]
pub struct Kernel(Arc<Running>);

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
    seed: Option<u64>,
    release: Option<PathBuf>,
    memory: bool,
    stderr: bool,
    protocols: BTreeMap<Vec<u8>, protocol::Served>,
}

impl Kernel {
    /// Returns the builder of the kernel of the host `credential` is of, which reaches the other
    /// kernels through `wire` and keeps its files in `directories`.
    pub fn host(credential: Credential<Host>, wire: impl Wire, directories: Directories) -> Builder {
        Builder {
            credential,
            wire: Arc::new(wire),
            directories,
            proc: Arc::new(proc::System),
            clock: Arc::new(clock::System::new()),
            seed: None,
            release: None,
            memory: false,
            stderr: false,
            protocols: BTreeMap::new(),
        }
    }

    /// Returns the kernel's endpoint id on the wire.
    pub fn id(&self) -> EndpointId {
        self.0.0.id()
    }

    /// Returns the declaration the kernel applies, or `None` before it has one.
    pub fn declaration(&self) -> Option<Arc<Declaration>> {
        self.0.0.declaration()
    }

    /// Applies `signed` where the locket's key signed it and its serial is above the one the
    /// kernel applies.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the signature is not the locket key's, or the serial is
    /// below the one applied.
    pub fn declare(&self, signed: Signed) -> Result<()> {
        self.0.0.declare(signed)
    }

    /// Returns what the kernel runs.
    pub fn status(&self) -> Status {
        self.0.0.status()
    }

    /// Makes `handler` the handler of `package`, by name and major version, for the native
    /// component `component` on this kernel.
    pub fn register(&self, component: &str, package: &str, handler: impl Handler) {
        self.0.0.register(component, package, Arc::new(handler));
    }

    /// Returns the client of the native component `component` of this host: what it sends is
    /// from `component@<host>`.
    pub fn native(&self, component: &str) -> Native {
        Native {
            inner: Arc::downgrade(&self.0.0),
            component: component.to_owned(),
        }
    }
}

/// A native component of a kernel's host, as a client: its imports, the components it sends to
/// by name, and the protocols it dials.
#[derive(Debug, Clone)]
pub struct Native {
    inner: Weak<Inner>,
    component: String,
}

impl Native {
    /// Returns the component it sends as.
    pub fn component(&self) -> &str {
        &self.component
    }

    /// Opens a stream on the protocol `alpn` to the native component that serves it on `host`,
    /// and returns it once that host's kernel admits it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the declaration names no such host or the kernel does not
    /// admit the stream, and [`Error::Retry`] where the host is unreachable.
    pub async fn open(&self, host: &str, alpn: &[u8]) -> Result<Stream> {
        self.kernel()?.open(&self.component, host, alpn).await
    }

    /// Returns the kernel, while it runs.
    fn kernel(&self) -> Result<Arc<Inner>> {
        self.inner
            .upgrade()
            .ok_or_else(|| Error::Retry("kernel stopped".into()))
    }
}

impl locket::Client for Native {
    async fn send_bytes(
        &self,
        package: &str,
        interface: Interface,
        request: Vec<u8>,
    ) -> Result<Vec<u8>> {
        let kernel = self.kernel()?;
        As(&kernel, &self.component)
            .send_bytes(package, interface, request)
            .await
    }
}

impl locket::native::Client for Native {
    async fn send_bytes_to(
        &self,
        component: &str,
        host: Option<&str>,
        package: &str,
        request: Vec<u8>,
    ) -> Result<Vec<u8>> {
        let kernel = self.kernel()?;
        let place = kernel.place(component, host)?;
        let import = Import {
            package: package.to_owned(),
            interface: Interface::Client,
        };
        kernel
            .send(place, &self.component, component, import, request)
            .await
    }
}

impl Builder {
    /// Runs the host's programs through `proc`.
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

    /// Keeps the store in memory in place of the state directory.
    #[cfg(feature = "test-utils")]
    pub fn memory(self) -> Builder {
        Builder {
            memory: true,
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

    /// Serves `protocol`, of the native component `component`, on the ALPN `alpn`: each stream
    /// is admitted as a request on the `client` of `package` from the component that opens it.
    pub fn serve(
        mut self,
        component: &str,
        package: &str,
        alpn: &[u8],
        protocol: impl Protocol,
    ) -> Builder {
        let served = protocol::Served {
            component: component.to_owned(),
            package: package.to_owned(),
            protocol: Arc::new(protocol),
        };
        self.protocols.insert(alpn.to_vec(), served);
        self
    }

    /// Starts the kernel: opens its store, answers its wire, applies the declaration it keeps,
    /// and reads the newest from `log`.
    ///
    /// # Errors
    ///
    /// Returns the error of a store, a state directory or a release that does not open.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime.
    pub async fn start(self) -> io::Result<Kernel> {
        Ok(Kernel(Arc::new(Running(Inner::start(self).await?))))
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
