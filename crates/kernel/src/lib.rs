//! The kernel: the only native program on a host, and a library used by the command.
//!
//! A kernel delivers a request from a principal to the export that a route binds. A request is a
//! call of one function of an interface: its values, and a `BoxStream` for each stream among
//! them ([`Message`]). It is handled by an instance's export on this kernel, by a native
//! component, or by another kernel reached through the kernel's [`net::Endpoint`]. Every request
//! is admitted in one place, by the declaration. A request from a component is admitted if the
//! declaration assigns the component and routes its import to the target
//! ([`Declaration::admits`]). A request from the operator is admitted if its endpoint's key is the
//! locket's key. The kernel's endpoint accepts connections only from members: a host listed in the
//! declaration, or the operator, which is the only member of a kernel that has no declaration.
//! The response to a request is the `ok` value of its function's `result<_, error>`, and the
//! `error` value is the request's error.
//!
//! There are five native components, linked into the kernel: `kernel` itself, which receives
//! declarations and returns the one it has stored; `log`, whose store is under the kernel's state;
//! `object`, the host's objects; `proc`, the host's programs ([`Proc`]); and, on a host, `ssh`,
//! which runs one `sshd -i` per session through `proc`, with the keys derived from the host's seed.
//! In addition to requests, the endpoint accepts streams of the log's protocol ([`ALPNS`]).
//!
//! A kernel has two inputs: what it runs, and its membership. Its membership is the newest signed
//! declaration it applies, whether passed to it directly or published on `locket:declaration`,
//! which it stores on disk, so a kernel can start without the log; it decides who the kernel
//! admits and which hosts store the log and the objects. A host's kernel ([`Kernel::host`]) also
//! derives what it runs from that declaration: the components it assigns to the host, each acting
//! as itself there. It publishes its status and its components' diagnostics. The operator's
//! kernel ([`Kernel::operator`]) runs the components the command places on the operator and the
//! native components, each acting as the operator, and writes its components' standard error to
//! this process's standard error.
//!
//! # Linking a component
//!
//! A WebAssembly component is read from the file named by its [`Source`], under the kernel's
//! release ([`Builder::release`]) or the host's root ([`Directories::root`]), and linked one import
//! at a time. An import not listed in its world is rejected. Every `wasi:` interface except
//! `wasi:http/handler` is implemented by the kernel, within the component's grants. An interface
//! of `log`, `object` or `proc` is linked to that native component, within the component's grants.
//! Any other interface is linked to the target of its route ([`Declaration::route`]), using only
//! the component's types. An imported `wasi:http/handler` reaches the component that owns the
//! request's name ([`Declaration::named`]).
//!
//! # Instances
//!
//! A component runs as one long-lived instance, which handles its requests concurrently, with its
//! memory limited by the declaration. A guest that computes without awaiting yields its worker to
//! the runtime at each of wasmtime's epochs, so no instance occupies a worker indefinitely. An
//! export of `wasi:cli/run` is called once the instance starts. A trap ends the instance: its
//! requests in flight fail with [`Error::Retry`](schema::Error::Retry), and a new instance starts
//! after a wait that doubles with each consecutive trap, up to one minute. When a component's
//! declaration changes, the component is replaced once its replacement is running: the new
//! instance loads alongside the old one, which handles every request until then. A failed load is
//! retried with the same backoff as a trap.
//!
//! # Examples
//!
//! Starting a host's kernel:
//!
//! ```no_run
//! use identity::{Credential, Host};
//! use kernel::{Directories, Kernel};
//!
//! # async fn run(
//! #     credential: Credential<Host>,
//! #     release: std::path::PathBuf,
//! #     port: u16,
//! # ) -> Result<(), Box<dyn std::error::Error>> {
//! let endpoint = net::Endpoint::builder(credential.seed().endpoint_key())
//!     .relay(credential.relay().cloned())
//!     .port(Some(port))
//!     .alpns(kernel::ALPNS)
//!     .bind()
//!     .await?;
//! let directories = Directories {
//!     root: "/".into(),
//!     state: "/var/lib/locket".into(),
//! };
//! let kernel = Kernel::host(credential, endpoint, directories)
//!     .release(release)
//!     .start()
//!     .await?;
//! # Ok(())
//! # }
//! ```
//!
//! [`Declaration::admits`]: schema::declaration::Declaration::admits
//! [`Declaration::route`]: schema::declaration::Declaration::route
//! [`Declaration::named`]: schema::declaration::Declaration::named
//! [`Source`]: schema::declaration::Source

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use identity::{Credential, EndpointId, Host, Locket, Seed};
use schema::declaration::{Component, Declaration, Signed};
use schema::kernel::Status;
use schema::native::Request;
use schema::{Name, Result};
use tokio_util::task::AbortOnDropHandle;
use wasmtime_wasi::HostWallClock;

mod assignment;
mod bindings;
mod clock;
mod codec;
mod engine;
mod inner;
mod instance;
mod link;
mod message;
mod names;
mod native;
mod pipe;
mod proc;
mod send;
mod setting;
mod signer;
mod state;
mod web;
mod wire;

pub use bindings::proc::proc::Command;
pub use net::Message;
pub use object::Room;
pub use proc::{Proc, Process, SystemProc};
pub use web::{HttpRequest, HttpResponse, Internet, Io};

use assignment::Assignment;
use clock::{Clock, SystemWall};
use inner::{Identity, Inner};

/// The ALPNs of the protocols a kernel's endpoint accepts in addition to requests: the log's
/// protocol. The endpoint passed to a kernel must be bound with them ([`net::Builder::alpns`]).
pub const ALPNS: &[&[u8]] = &[log::ALPN];

/// An error that prevents a kernel from starting.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The kernel's state directory cannot be created.
    #[error("failed to create the kernel's state directory")]
    State(#[source] io::Error),
    /// `object`'s store cannot be opened.
    #[error("failed to open the object store")]
    Object(#[source] io::Error),
    /// `ssh`'s files cannot be written.
    #[error("failed to write the ssh server's files")]
    Ssh(#[source] ssh::Error),
}

/// The directories where a kernel stores its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Directories {
    /// The directory that the paths of a `filesystem` grant are relative to: `/` on a host.
    pub root: PathBuf,
    /// The directory containing each component's `/state`, by component name. The kernel's own
    /// files, including its declaration, are under `kernel`'s directory, and the files of `log`,
    /// `object` and `ssh` are under their own directories.
    pub state: PathBuf,
}

/// A running kernel. Clones share the kernel, which stops each of its components once the last
/// clone is dropped.
#[derive(Clone)]
pub struct Kernel {
    inner: Arc<Inner>,
    /// The kernel's own tasks: handling its endpoint's arrivals and its work with the log. They
    /// are aborted once the last clone is dropped.
    _tasks: Arc<[AbortOnDropHandle<()>]>,
}

impl fmt::Debug for Kernel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Kernel")
            .field("inner", &self.inner)
            .finish_non_exhaustive()
    }
}

impl Kernel {
    /// Returns a builder for the kernel of the host identified by `credential`, which reaches the
    /// other kernels through `endpoint` and stores its files in `directories`. The kernel runs the
    /// components the declaration assigns to its host, and it and its components act as
    /// themselves there.
    pub fn host(
        credential: Credential<Host>,
        endpoint: net::Endpoint,
        directories: Directories,
    ) -> Builder {
        Builder::new(Identity::Host(credential), None, endpoint, directories)
    }

    /// Returns a builder for the operator's kernel of the locket `name`, whose key is `locket`.
    /// The kernel runs `components`, the components the command places on the operator, each with
    /// its settings given as values, and the native components, whatever declaration it applies.
    /// The declarations it applies decide only its membership. The kernel and its components act
    /// as the operator. `endpoint` must be bound with the locket's key.
    pub fn operator(
        name: Name,
        locket: Seed<Locket>,
        components: impl IntoIterator<Item = (Name, Component)>,
        endpoint: net::Endpoint,
        directories: Directories,
    ) -> Builder {
        let identity = Identity::Operator {
            locket: name,
            seed: Arc::new(locket),
        };
        let assignment = Assignment::new(components.into_iter().collect());
        Builder::new(identity, Some(assignment), endpoint, directories)
    }

    /// Returns the kernel's endpoint id.
    pub fn id(&self) -> EndpointId {
        self.inner.endpoint.id()
    }

    /// Applies `signed` if it is signed with the locket's key and its serial is greater than the
    /// serial of the declaration the kernel has stored, and stores it on disk. Passing the stored
    /// declaration again has no effect.
    ///
    /// # Errors
    ///
    /// Returns [`schema::Error::Reject`] if the signature is not from the locket's key, or the
    /// serial is not greater than the stored serial.
    pub fn declare(&self, signed: Signed) -> Result<()> {
        self.inner.declare(signed)
    }

    /// Returns the declaration the kernel applies, or `None` before it has one.
    pub fn declaration(&self) -> Option<Arc<Declaration>> {
        self.inner.declaration()
    }

    /// Returns the kernel's status, which describes what it runs.
    pub fn status(&self) -> Status {
        self.inner.status()
    }

    /// Returns the time of the kernel's wall clock, which `log` uses to timestamp events.
    pub fn now(&self) -> std::time::SystemTime {
        std::time::UNIX_EPOCH + HostWallClock::now(&self.inner.clock)
    }

    /// Returns the log, accessed as the kernel's principal: `kernel` of its host, or the
    /// operator.
    pub fn log(&self) -> &log::Log {
        &self.inner.log
    }

    /// Sends `request` as the component `sender` of this kernel to `target`, on this kernel if
    /// `host` is `None`, otherwise on the kernel of `host`. Returns the response, which is the
    /// `ok` value of the function's `result<_, error>`.
    ///
    /// # Errors
    ///
    /// Returns the function's `error`. Returns [`schema::Error::Retry`] if the kernel has no
    /// declaration or the target is unreachable, and [`schema::Error::Reject`] if no route admits
    /// the request or the response does not match its type.
    pub async fn request<R: Request>(
        &self,
        sender: &Name,
        host: Option<&Name>,
        target: &Name,
        request: impl Into<Message<R>>,
    ) -> Result<Message<R::Response>> {
        let head = wire::Head {
            sender: sender.clone(),
            target: target.clone(),
            interface: R::INTERFACE.to_owned(),
            function: R::FUNCTION.to_owned(),
        };
        let request = message::encode(request.into())?;
        let response = self.inner.send(head, host, request).await?;
        message::decode(response)
    }

    /// Stops the kernel, as if its machine were powered off. Each running instance ends, and its
    /// requests in flight fail with [`schema::Error::Retry`]. The endpoint leaves the network, and
    /// everything in flight to or from it ends with an error. The log's store is closed. The
    /// kernel's directories are kept.
    pub async fn stop(self) {
        self.inner.stop();
        self.inner.endpoint.close().await;
        self.inner.natives.log.close().await;
    }
}

/// A builder for a [`Kernel`].
#[must_use]
pub struct Builder {
    identity: Identity,
    /// What the kernel runs, or `None` to derive it from each declaration the kernel applies.
    assignment: Option<Assignment>,
    endpoint: net::Endpoint,
    directories: Directories,
    release: Option<PathBuf>,
    proc: Arc<dyn Proc>,
    /// The kernel's single clock.
    clock: Clock,
    /// Where `object` stores its data, or on disk under the kernel's state if `None`.
    room: Option<Room>,
    /// The seed that every random value of the kernel and its components is derived from: each
    /// component's WASI randomness, and `log`'s store ids and Raft node. Taken from the operating
    /// system's randomness if none is given.
    seed: [u8; 32],
    /// The resolver and sender used for each request to the internet: a component's
    /// `wasi:http/client` request admitted by its grant, and `object`'s requests. Also used to
    /// resolve the names listed in a component's `connect` grant.
    internet: Arc<dyn Internet>,
}

impl fmt::Debug for Builder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Builder")
            .field("endpoint", &self.endpoint)
            .field("directories", &self.directories)
            .field("release", &self.release)
            .finish_non_exhaustive()
    }
}

impl Builder {
    /// Returns a builder for the kernel identified by `identity` that runs `assignment`, or what
    /// each declaration it applies assigns to its host if `assignment` is `None`, with a host's
    /// defaults.
    fn new(
        identity: Identity,
        assignment: Option<Assignment>,
        endpoint: net::Endpoint,
        directories: Directories,
    ) -> Builder {
        Builder {
            identity,
            assignment,
            endpoint,
            directories,
            release: None,
            proc: Arc::new(SystemProc),
            clock: Clock::new(SystemWall),
            room: None,
            seed: system_seed(),
            internet: Arc::new(send::SystemInternet),
        }
    }

    /// Reads each component of the release from `directory`, as `<name>/component.wasm`. A
    /// kernel without a release loads none of its components.
    pub fn release(self, directory: impl Into<PathBuf>) -> Builder {
        Builder {
            release: Some(directory.into()),
            ..self
        }
    }

    /// Runs the host's programs, as `proc` and `ssh` run them, through `proc`.
    pub fn proc(self, proc: impl Proc) -> Builder {
        Builder {
            proc: Arc::new(proc),
            ..self
        }
    }

    /// Reads the wall time from `wall` instead of the system's wall clock. The kernel has a single
    /// clock, which its instances read as `wasi:clocks`, `log` uses to timestamp events, and
    /// tokens use as their issue time. Its wall time comes from `wall`, and its monotonic time is
    /// tokio's time, which every timer of the kernel and each wait in an instance's `wasi:clocks`
    /// waits on.
    pub fn clock(self, wall: impl HostWallClock + Sync + 'static) -> Builder {
        Builder {
            clock: Clock::new(wall),
            ..self
        }
    }

    /// Stores `object`'s data in `room` instead of on disk under the kernel's state. A kernel
    /// whose store is in memory takes no lock on disk, so any number of them can run side by side.
    pub fn room(self, room: Room) -> Builder {
        Builder {
            room: Some(room),
            ..self
        }
    }

    /// Derives every random value of the kernel and its components from `seed` instead of the
    /// operating system's randomness: each component's WASI randomness, derived from the seed,
    /// the kernel and the component's name, and `log`'s store ids and Raft node.
    pub fn seed(self, seed: u64) -> Builder {
        Builder {
            seed: blake3::derive_key("locket 2026-12-11 kernel seed", &seed.to_le_bytes()),
            ..self
        }
    }

    /// Resolves names and sends each request to the internet through `internet`, instead of the
    /// system's resolver and the internet's hosts. This covers a component's `wasi:http/client`
    /// request, once its grant lists the request's host, `object`'s requests, and the names listed
    /// in a component's `connect` grant. The kernel decides which resolved address a request or a
    /// connection reaches.
    pub fn internet(self, internet: impl Internet) -> Builder {
        Builder {
            internet: Arc::new(internet),
            ..self
        }
    }

    /// Starts the kernel: opens `log`, `object`, and on a host `ssh`, starts accepting on its
    /// endpoint, applies its stored declaration, and runs the components the declaration assigns.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if a native component or the state directory cannot be created.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime.
    pub async fn start(self) -> std::result::Result<Kernel, Error> {
        let (inner, diagnostics) = Inner::start(self).await?;
        let weak = Arc::downgrade(&inner);
        let mut tasks = vec![
            tokio::spawn(wire::accept(weak.clone(), inner.endpoint.clone())),
            tokio::spawn(native::own::read(
                weak.clone(),
                inner.log.clone(),
                inner.declarations(),
            )),
        ];
        if inner.identity.host().is_some() {
            tasks.push(tokio::spawn(native::own::publish_status(
                weak,
                inner.changed.clone(),
                inner.log.clone(),
            )));
            tasks.push(tokio::spawn(native::own::publish_diagnostics(
                diagnostics,
                inner.log.clone(),
            )));
        }
        Ok(Kernel {
            inner,
            _tasks: tasks.into_iter().map(AbortOnDropHandle::new).collect(),
        })
    }
}

/// Returns a seed taken from the operating system's randomness.
///
/// # Panics
///
/// Panics if the operating system's random source fails.
fn system_seed() -> [u8; 32] {
    let mut seed = [0; 32];
    getrandom::fill(&mut seed).expect("the operating system's random source fills 32 bytes");
    seed
}

/// Returns whether the kernel runs on a single-threaded runtime, as in a simulation, where every
/// task runs in the order the runtime polls it. On such a runtime, blocking work runs in place
/// ([`blocking`]), as does each file operation of a guest, and a guest continues without yielding
/// at each epoch ([`engine::store`]). On a multi-threaded runtime, blocking work moves off the
/// worker and a guest yields its worker at each epoch.
///
/// # Panics
///
/// Panics outside a tokio runtime.
pub(crate) fn ordered() -> bool {
    use tokio::runtime::{Handle, RuntimeFlavor};

    Handle::current().runtime_flavor() == RuntimeFlavor::CurrentThread
}

/// Runs the blocking function `f` on the calling task's thread and returns its result. On a
/// single-threaded runtime, it runs in polling order ([`ordered`]). On any other runtime, the
/// thread's other tasks are first moved to another worker ([`tokio::task::block_in_place`]).
pub(crate) fn blocking<T>(f: impl FnOnce() -> T) -> T {
    if ordered() {
        f()
    } else {
        tokio::task::block_in_place(f)
    }
}
