//! The kernel: the one native program on a host, and a library in the command.
//!
//! A kernel does one thing: it delivers a request from a principal to the export a route binds.
//! A request is the call of one function of an interface: its values, and a `BoxStream` for each
//! stream among them ([`Message`]). It is answered by an instance's export on this kernel, by a
//! native component, or by another kernel reached on the kernel's [`net::Endpoint`]. Every request
//! is admitted in one place, by the declaration: from a component, where the declaration places it
//! and routes its import to the target ([`Declaration::admits`]); from the operator, whose
//! endpoint's key is the locket's; a declaration handed to the kernel, from anyone, its signature
//! being its authority. A request is answered the `ok` of its function's `result<_, error>`, and
//! its `error` is the request's.
//!
//! The native components are five, linked into the kernel: `kernel` itself, handed declarations
//! and asked for the one it keeps; `log`, its store under the kernel's state; `object`, the host's
//! objects; `proc`, the host's programs ([`Proc`]); and, on a host, `ssh`, one `sshd -i`
//! per session, run through `proc`, with the keys the host's seed derives. Beside requests, the
//! endpoint accepts the streams of the log's protocol ([`ALPNS`]) from a
//! member: a host the declaration lists, or the operator.
//!
//! A host's kernel ([`Kernel::host`]) runs what the declaration places on its host, each
//! component acting as itself there; it tells each watcher there the events of its topics, and
//! publishes its status and its components' diagnostics. The operator's ([`Kernel::operator`])
//! runs the components it is built with, routed among themselves and the natives, each acting as
//! the operator, and writes its components' standard error to this process's. Each applies the
//! newest signed declaration, handed to it or published on `locket:declaration`, and keeps it on
//! disk, so a kernel starts without the log.
//!
//! # Linking a component
//!
//! A component of WebAssembly is read from the file its [`Source`] names, under the kernel's
//! release ([`Builder::release`]) or the host's root ([`Directories::root`]), and linked import by
//! import. An import its world does not list is refused. A `wasi:` interface but
//! `wasi:http/handler` is the kernel's own, within the component's grants. An interface of `log`,
//! `object` or `proc` is linked to that native, within the component's grants. Any other is linked
//! to the target of its route ([`Declaration::route`]), from the component's types alone. An
//! imported `wasi:http/handler` reaches the component a request's name belongs to
//! ([`Declaration::named`]).
//!
//! # Instances
//!
//! A component runs as one long-lived instance, which serves its requests concurrently, its
//! memory bounded by the declaration; a guest that computes without awaiting yields its worker to
//! the runtime at each of wasmtime's epochs, so no instance holds a worker. An export of
//! `wasi:cli/run` is called once the instance starts. A trap ends the instance: its requests in
//! flight are answered [`Error::Retry`](schema::Error::Retry), and a new instance starts after a
//! wait that doubles with each consecutive trap, up to a minute. A component whose statement
//! changes is replaced once its replacement runs: the new instance loads beside the old, which
//! serves every request until then, and a load that fails is tried again with the backoff of a
//! trap.
//!
//! # Examples
//!
//! A host's kernel:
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
use wasmtime_wasi_http::WasiHttpHooks;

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

use clock::{Clock, SystemWall};
use inner::{Identity, Inner};

/// The ALPNs of the protocols a kernel's endpoint accepts beside requests: the log's. An endpoint
/// a kernel is given is bound with them ([`net::Builder::alpns`]).
pub const ALPNS: &[&[u8]] = &[log::ALPN];

/// What a kernel fails to start at.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The kernel's state directory is not made.
    #[error("failed to make the kernel's state directory")]
    State(#[source] io::Error),
    /// `object`'s store does not open.
    #[error("failed to open `object`'s store")]
    Object(#[source] io::Error),
    /// `ssh`'s files are not written.
    #[error("failed to write `ssh`'s files")]
    Ssh(#[source] ssh::Error),
}

/// The directories a kernel keeps its files in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Directories {
    /// The directory the paths of a `filesystem` grant are under: `/` on a host.
    pub root: PathBuf,
    /// The directory of each component's `/state`, by the component's name; the kernel's own
    /// files, its declaration among them, are under `kernel`'s, and `log`'s, `object`'s and
    /// `ssh`'s under theirs.
    pub state: PathBuf,
}

/// A kernel, running. Clones share the kernel: it stops each component it runs once the last is
/// dropped.
#[derive(Clone)]
pub struct Kernel {
    inner: Arc<Inner>,
    /// The kernel's own tasks: its endpoint's arrivals, and its work with the log; aborted once
    /// the last clone is dropped.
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
    /// Returns the builder of the kernel of the host `credential` is of, which reaches the other
    /// kernels through `endpoint` and keeps its files in `directories`. It runs what the
    /// declaration places on its host; it and its components act as themselves there.
    pub fn host(
        credential: Credential<Host>,
        endpoint: net::Endpoint,
        directories: Directories,
    ) -> Builder {
        Builder::new(Identity::Host(credential), endpoint, directories)
    }

    /// Returns the builder of the operator's kernel of the locket `name`, whose key is `locket`,
    /// which runs `components`, each with its settings as values, whatever the declaration
    /// states; it and they act as the operator. `endpoint` is bound under the locket's key.
    pub fn operator(
        name: Name,
        locket: Seed<Locket>,
        components: impl IntoIterator<Item = (Name, Component)>,
        endpoint: net::Endpoint,
        directories: Directories,
    ) -> Builder {
        let identity = Identity::operator(name, locket, components.into_iter().collect());
        Builder::new(identity, endpoint, directories)
    }

    /// Returns the kernel's endpoint id.
    pub fn id(&self) -> EndpointId {
        self.inner.endpoint.id()
    }

    /// Applies `signed` where the locket's key signed it and its serial is above the one the
    /// kernel keeps, and keeps it on disk. The declaration kept, handed again, changes nothing.
    ///
    /// # Errors
    ///
    /// Returns [`schema::Error::Reject`] where the signature is not the locket key's, or the
    /// serial is not above the one kept.
    pub fn declare(&self, signed: Signed) -> Result<()> {
        self.inner.declare(signed)
    }

    /// Returns the declaration the kernel applies, or `None` before it has one.
    pub fn declaration(&self) -> Option<Arc<Declaration>> {
        self.inner.declaration()
    }

    /// Returns what the kernel runs.
    pub fn status(&self) -> Status {
        self.inner.status()
    }

    /// Returns the time of the kernel's wall clock, which `log` stamps events by.
    pub fn now(&self) -> std::time::SystemTime {
        std::time::UNIX_EPOCH + HostWallClock::now(&self.inner.clock)
    }

    /// Returns the log, as the kernel's principal reaches it: `kernel` of its host, or the
    /// operator.
    pub fn log(&self) -> &log::Log {
        &self.inner.log
    }

    /// Sends `request` as the component `sender` of this kernel to `target`: on this kernel
    /// where `host` is `None`, or on the kernel of `host`. Returns the response: the `ok` of the
    /// function's `result<_, error>`.
    ///
    /// # Errors
    ///
    /// Returns the function's `error`; [`schema::Error::Retry`] where the kernel holds no
    /// declaration or the target is unreachable, and [`schema::Error::Reject`] where no route
    /// admits the request, or the response is not of its type.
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

    /// Stops the kernel, as its machine powered off: each instance it runs ends, its requests in
    /// flight answered [`schema::Error::Retry`]; its endpoint leaves the network and what is in
    /// flight to or from it ends with an error; and its log's store closes. Its directories
    /// stay.
    pub async fn stop(self) {
        self.inner.stop();
        self.inner.endpoint.close().await;
        self.inner.natives.log.close().await;
    }
}

/// The builder of a [`Kernel`].
#[must_use]
pub struct Builder {
    identity: Identity,
    endpoint: net::Endpoint,
    directories: Directories,
    release: Option<PathBuf>,
    proc: Arc<dyn Proc>,
    /// The kernel's one clock.
    clock: Clock,
    /// Where `object` keeps its store: on disk under the kernel's state where `None`.
    room: Option<Room>,
    /// The seed every random value of the kernel and its components derives from: each component's
    /// WASI randomness, and `log`'s store ids and Raft node; the operating system's randomness where
    /// none is given.
    seed: [u8; 32],
    /// What sends each request to the internet: a component's `wasi:http/client` request its
    /// grant admits, and `object`'s.
    internet: web::Internet,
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
    /// Returns the builder of the kernel `identity` is, with the defaults of a host.
    fn new(identity: Identity, endpoint: net::Endpoint, directories: Directories) -> Builder {
        Builder {
            identity,
            endpoint,
            directories,
            release: None,
            proc: Arc::new(SystemProc),
            clock: Clock::new(SystemWall),
            room: None,
            seed: system_seed(),
            internet: web::internet(),
        }
    }

    /// Reads each component of the release from `directory`, as `<name>/component.wasm`. A
    /// kernel with no release loads none of its components.
    pub fn release(self, directory: impl Into<PathBuf>) -> Builder {
        Builder {
            release: Some(directory.into()),
            ..self
        }
    }

    /// Runs the host's programs through `proc`, as `proc` and `ssh` run them.
    pub fn proc(self, proc: impl Proc) -> Builder {
        Builder {
            proc: Arc::new(proc),
            ..self
        }
    }

    /// Reads the wall time from `wall`, in place of the system's. The kernel has one clock, which
    /// its instances read as `wasi:clocks`, `log` stamps events by and tokens are issued at: its
    /// wall time is `wall`'s, and its monotonic time is tokio's, which every timer of the kernel and
    /// each wait of an instance's `wasi:clocks` waits on.
    pub fn clock(self, wall: impl HostWallClock + Sync + 'static) -> Builder {
        Builder {
            clock: Clock::new(wall),
            ..self
        }
    }

    /// Keeps `object`'s store in `room`, in place of on disk under the kernel's state. A kernel
    /// whose store is in memory takes no lock on disk, so any number run beside one another.
    pub fn room(self, room: Room) -> Builder {
        Builder {
            room: Some(room),
            ..self
        }
    }

    /// Derives every random value of the kernel and its components from `seed`, in place of the
    /// operating system's randomness: each component's WASI randomness, from the seed, its kernel
    /// and its name, and `log`'s store ids and Raft node.
    pub fn seed(self, seed: u64) -> Builder {
        Builder {
            seed: blake3::derive_key("locket 2026-12-11 kernel seed", &seed.to_le_bytes()),
            ..self
        }
    }

    /// Sends each request to the internet through `hooks`, in place of the internet's hosts: a
    /// component's `wasi:http/client` request, once its grant names the request's host, and
    /// `object`'s.
    pub fn internet(self, hooks: impl WasiHttpHooks + Clone + Sync + 'static) -> Builder {
        let internet: web::Internet = Arc::new(move || Box::new(hooks.clone()));
        Builder { internet, ..self }
    }

    /// Starts the kernel: opens `log`, `object`, and on a host `ssh`; accepts on its endpoint;
    /// applies the declaration it keeps; and runs what it places.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] where a native component or the state directory is not made.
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
        if let Some(host) = inner.identity.host() {
            tasks.push(tokio::spawn(native::delivery::deliver(
                weak.clone(),
                inner.natives.log.clone(),
                host.clone(),
                inner.declarations(),
            )));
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

/// Returns a seed of the operating system's randomness.
///
/// # Panics
///
/// Panics where the operating system's random source fails.
fn system_seed() -> [u8; 32] {
    let mut seed = [0; 32];
    getrandom::fill(&mut seed).expect("the operating system's random source fills 32 bytes");
    seed
}

/// Returns whether the kernel runs on a runtime of one thread, as a simulation's, where every
/// task runs in the order the runtime polls it. There, work that blocks runs in place
/// ([`blocking`]), as does each file operation of a guest, and a guest runs on at each epoch
/// ([`engine::store`]). On a runtime of more threads, work that blocks leaves the worker and a
/// guest yields its worker at each epoch.
///
/// # Panics
///
/// Panics outside a tokio runtime.
pub(crate) fn ordered() -> bool {
    use tokio::runtime::{Handle, RuntimeFlavor};

    Handle::current().runtime_flavor() == RuntimeFlavor::CurrentThread
}

/// Runs `f`, which blocks, on the thread of the task that calls it, and returns its result: a
/// runtime of one thread runs it in the order it polls ([`ordered`]); any other first hands the
/// thread's other tasks to another worker ([`tokio::task::block_in_place`]).
pub(crate) fn blocking<T>(f: impl FnOnce() -> T) -> T {
    if ordered() {
        f()
    } else {
        tokio::task::block_in_place(f)
    }
}
