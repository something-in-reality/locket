//! The kernel: the one native program on a host.
//!
//! A kernel does one thing: it delivers a request from a principal to a named export, where a
//! route of the newest [`Declaration`] allows it. It knows nothing of topics, blobs or nix: it
//! reads the declaration as any reader does, and fetches a component's WebAssembly as any client
//! of `blob` does.
//!
//! # The floor
//!
//! A kernel reaches outside itself through three traits, so a whole locket runs in one process
//! under fakes (the module `test`, behind the feature `test-utils`):
//!
//! | Trait | Reaches | Real | Test |
//! |---|---|---|---|
//! | [`Wire`] | The other kernels | [`wire::Iroh`]: irpc over iroh | `test::Network` |
//! | [`Proc`] | The host's programs | [`proc::System`]: `tokio::process` | `test::Programs` |
//! | [`Clock`] | The time | [`clock::System`] | `test::Paused`: tokio's paused clock |
//!
//! Its files are under the [`Directories`] it is built with.
//!
//! # Applying a declaration
//!
//! A host's kernel reads the newest declaration as [`Principal::Host`], through `log`; before
//! `log` answers, it applies the one its cache holds, or one an operator hands it
//! ([`kernel::Request::Declare`](locket::kernel::Request::Declare)). An operator's kernel applies
//! what [`Kernel::declare`] hands it. For each component the declaration places on its host (an
//! operator: each of [`Hosts::Operator`](locket::declaration::Hosts::Operator)), the kernel
//! obtains its WebAssembly by hash, from the cache, from `blob`, or from the operator that handed
//! the declaration; links it; and runs it. It stops a component the declaration drops, and
//! replaces one whose statement changes.
//!
//! # Linking a component
//!
//! An import `<ns>:<pkg>/<client|producer|reader|consumer>@<version>` is linked to `send`, which
//! resolves [`Declaration::route`] and [`Declaration::host`] and delivers on this host or over
//! the wire. The receiving kernel names the principal and checks [`Declaration::admits`], and
//! nothing else. WASI reaches what the component's [`Grants`](locket::declaration::Grants) name;
//! `wasi:config/store` carries its settings and [`locket::setting`]'s; `locket:proc/proc` runs
//! the programs its grant names through [`Proc`]. An imported `wasi:http/handler` is routed by
//! name ([`Declaration::named`]), after the kernel verifies the person's token and checks
//! [`Declaration::opens`].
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
//! A kernel built with a host's credential ([`Kernel::host`]) is [`Principal::Host`]; one built
//! with the locket's key ([`Kernel::operator`]) is [`Principal::Operator`], proven to each host
//! by a token ([`identity::paseto`]) for its endpoint, signed by the locket's key. The wire names
//! the peer; the declaration's [`Host::id`](locket::declaration::Host::id) names its host.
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
//!     cache: "/var/cache/locket".into(),
//! };
//! let kernel = Kernel::host(credential, wire, directories).start();
//! # Ok(())
//! # }
//! ```

use std::path::PathBuf;
use std::sync::Arc;

use identity::{Credential, EndpointId, Host, Locket, Seed};
use locket::declaration::Declaration;
use locket::kernel::Status;
use locket::{Client, Interface, Principal, Request, Result};

mod bindings;
pub mod clock;
mod handler;
mod inner;
mod instance;
mod names;
pub mod proc;
mod runtime;
pub mod setting;
mod state;
mod streams;
#[cfg(feature = "test-utils")]
pub mod test;
mod web;
pub mod wire;

pub use clock::Clock;
pub use handler::Handler;
pub use proc::Proc;
pub use wire::Wire;

use inner::{Inner, Keys};

/// A kernel: of a host, or of an operator. Clones share the kernel, which stops each component
/// it runs once the last is dropped.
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
    /// The directory of each component's `/state`, by the component's name.
    pub state: PathBuf,
    /// The newest declaration, and the WebAssembly of each component loaded.
    pub cache: PathBuf,
}

/// The builder of a [`Kernel`].
#[must_use]
pub struct Builder {
    keys: Keys,
    wire: Arc<dyn Wire>,
    directories: Directories,
    proc: Arc<dyn Proc>,
    clock: Arc<dyn Clock>,
    seed: Option<u64>,
}

impl Kernel {
    /// Returns the builder of the kernel of the host `credential` is of, which reaches the other
    /// kernels through `wire` and keeps its files in `directories`.
    pub fn host(
        credential: Credential<Host>,
        wire: impl Wire,
        directories: Directories,
    ) -> Builder {
        Builder::new(Keys::Host(credential), Arc::new(wire), directories)
    }

    /// Returns the builder of an operator's kernel: one that holds the locket's key `locket`, and
    /// reaches the hosts through `wire`.
    pub fn operator(locket: Seed<Locket>, wire: impl Wire, directories: Directories) -> Builder {
        Builder::new(Keys::Operator(locket), Arc::new(wire), directories)
    }

    /// Returns the principal the kernel is: [`Principal::Host`] or [`Principal::Operator`].
    pub fn principal(&self) -> &Principal {
        self.0.0.principal()
    }

    /// Returns the kernel's endpoint id on the wire.
    pub fn id(&self) -> EndpointId {
        self.0.0.id()
    }

    /// Returns the declaration the kernel applies, or `None` before it has one.
    pub fn declaration(&self) -> Option<Arc<Declaration>> {
        self.0.0.declaration()
    }

    /// Applies `declaration`, as one an operator hands the kernel: until a host's kernel reads a
    /// newer one from `log`.
    pub fn declare(&self, declaration: Declaration) {
        self.0.0.declare(declaration, None);
    }

    /// Returns what the kernel runs.
    pub fn status(&self) -> Status {
        self.0.0.status()
    }

    /// Makes `handler` the handler of `package`, by name and major version, for the component
    /// `component` on this kernel: native code in place of WebAssembly, which the kernel does
    /// not load while a handler is registered for the component.
    pub fn register(&self, component: &str, package: &str, handler: impl Handler) {
        self.0.0.register(component, package, Arc::new(handler));
    }

    /// Sends `request` to the component `component` on the kernel of `host`, or, where `host` is
    /// `None`, where the declaration runs it: on this kernel for a component that runs in an
    /// operator, and else on [`Declaration::host`]'s.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`](locket::Error::Reject) where the declaration states no such
    /// host, or the receiving kernel does not admit this one, and
    /// [`Error::Retry`](locket::Error::Retry) where the host is unreachable.
    pub async fn send_to<R: Request>(
        &self,
        component: &str,
        host: Option<&str>,
        request: &R,
    ) -> Result<R::Response> {
        let bytes = locket::encode(request);
        let place = self.0.0.place(component, host)?;
        let response = self
            .0
            .0
            .send(place, None, component, R::PACKAGE, Interface::Client, bytes)
            .await?;
        locket::decode(&response)
    }
}

/// The kernel's own requests, as the principal it is: where the declaration routes a host's
/// reads, or an operator's requests.
impl Client for Kernel {
    async fn send_bytes(
        &self,
        package: &str,
        interface: Interface,
        request: Vec<u8>,
    ) -> Result<Vec<u8>> {
        self.0.0.send_own(package, interface, request).await
    }
}

impl Builder {
    /// Returns the builder of a kernel of `keys`, with the real `proc` and clock.
    fn new(keys: Keys, wire: Arc<dyn Wire>, directories: Directories) -> Builder {
        Builder {
            keys,
            wire,
            directories,
            proc: Arc::new(proc::System),
            clock: Arc::new(clock::System::new()),
            seed: None,
        }
    }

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

    /// Starts the kernel: answers its wire, applies the declaration its cache holds, and on a
    /// host reads the newest from `log`.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime.
    pub fn start(self) -> Kernel {
        Kernel(Arc::new(Running(Inner::start(self))))
    }
}

impl std::fmt::Debug for Builder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Builder")
            .field("keys", &self.keys)
            .field("directories", &self.directories)
            .field("seed", &self.seed)
            .finish_non_exhaustive()
    }
}
