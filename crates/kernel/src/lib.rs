//! The kernel: the only native program on a host, and a library used by the command.
//!
//! A kernel delivers a request from a caller to the component it is connected to. A request is a
//! call of one function of an interface: its values, and a `BoxStream` for each stream among them
//! ([`Message`]). It is handled by an instance's export on this kernel, by a native component, or
//! by another kernel reached through the kernel's [`net::Endpoint`]. Every request is admitted by
//! one rule, the declaration's. A request from a component is admitted if the declaration places
//! the component and connects it to the target for the name that is the request's first value
//! ([`Declaration::admits`]). A request from the locket's key is the operator's, the command's, if
//! its sender is `kernel`, and is admitted; any other sender there is a component at the operator's
//! site, admitted like any component. The kernel's endpoint accepts connections only from members:
//! a host listed in the declaration, or the operator's kernel, which is the only member of a kernel
//! that has no declaration. A user of the host makes a call through its kernel
//! ([`Kernel::answer`]), which vouches for the users that the declaration gives its host as it does
//! for its components, and is held to connections of its own. The response to a request is the `ok` value of its function's
//! `result<_, error>`, and the `error` value is the request's error.
//!
//! A native component is code in the program that runs the kernel, registered by name
//! ([`Builder::native`], [`Native`]), which handles each request whose target is its name. The kernel
//! knows no native component but itself: `locketd` and the tests register `database`. The kernel
//! also answers its own interface, `locket:kernel/host`, which receives declarations and returns the
//! ones it has stored, and reaches the database through its own connections, as any component does
//! ([`Database`]).
//! An instance runs the host's programs it is connected for ([`Proc`]), and one connected for the
//! directory `/` reads and writes the host's whole filesystem.
//!
//! A kernel has two inputs: what it runs, and its membership. Its membership is the newest signed
//! declaration it applies, whether passed to it directly or published on the topic of
//! [`Envelope`](schema::declaration::Envelope), which it stores on disk, so a kernel can start
//! without the database. A declaration's envelope is the same in every version; a kernel stores a
//! newer declaration whose format it cannot read beside the one it applies, and reports itself
//! failed until a newer system replaces it; it decides who the kernel admits. A host's kernel ([`Kernel::host`]) also derives what it runs from that
//! declaration: the components it assigns to the host, each acting as itself there. It publishes
//! its status. The operator's kernel ([`Kernel::operator`]) runs
//! the components the command runs and its own component, `kernel`, which is the operator; every
//! other acts as itself at the operator's site. It sends a request to any other component to the
//! host the declaration places that on. What a component writes to its standard output and error,
//! and why an instance ended, go to this process's standard error, one line each
//! ([`Builder::output`]).
//!
//! # Linking a component
//!
//! A WebAssembly component is read from the file named by its [`Source`], under the kernel's
//! release ([`Builder::release`]) or the host's root ([`Directories::root`]), and linked one import
//! at a time. An import not listed in its world is rejected. The kernel implements `wasi:cli`,
//! `wasi:clocks`, `wasi:random` and `wasi:config` for every component. Every other interface it
//! implements, and every one that another component answers, is refused unless the declaration
//! connects the component for the call ([`Connections`](schema::connection::Connections)). It
//! implements `wasi:filesystem`, for the directories a component is connected for; `wasi:sockets`,
//! over the host's network, for TCP and names ([`Builder::network`]); `locket:key`; and
//! `locket:kernel/programs`. Any other interface is linked to the component it is connected to, using
//! only the importer's types; a component that imports an interface it exports reaches its own
//! instance on the host that each request's first value names.
//! `wasi:http` is carried, not sent: `locket:kernel/apps`, which a kernel serves to the components
//! of its own host, reaches the `wasi:http/handler` of the app it names, and an imported
//! `wasi:http/client` reaches the component it is connected to on its kernel, `edge`. The kernel
//! has no HTTP client and no TLS.
//!
//! # Instances
//!
//! A component runs as one long-lived instance, which handles its requests concurrently, with its
//! memory limited by the declaration. A guest that computes without awaiting yields its worker to
//! the runtime at each of wasmtime's epochs, so no instance occupies a worker indefinitely. An
//! export of `wasi:cli/run` is called once the instance starts. A trap ends the instance, as does a
//! panic of the kernel's own code while it runs: its requests in flight fail with
//! [`Error::Retry`](schema::Error::Retry), and a new instance starts after a wait that doubles with
//! each consecutive trap, up to one minute. Each instance draws randomness of its own. When what a
//! component's instances are created from changes (its source, world, settings, connections or
//! memory), the component is replaced once its replacement is running: the new instance loads
//! alongside the old one, which handles every request until then but one for an interface that only
//! the new world exports, which is refused for now. A failed load is retried with the same backoff
//! as a trap.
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
//! [`Source`]: schema::declaration::Source

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::sync::Arc;

use identity::{Credential, Host, Locket, RelayUrl, Seed};
use schema::Request;
use schema::declaration::{Component, Declaration, Signed};
use schema::{Interface, Name, Result, UserName};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::task::AbortOnDropHandle;
use wasmtime::component::Linker;
use wasmtime_wasi::HostWallClock;

mod assignment;
mod bindings;
mod clock;
mod codec;
mod database;
mod engine;
#[cfg(test)]
mod fixture;
#[cfg(fuzzing)]
pub mod fuzz;
mod inner;
mod instance;
mod link;
mod names;
mod native;
mod own;
mod pipe;
mod proc;
mod read;
mod refused;
mod setting;
mod signer;
mod state;
mod user;
mod web;
mod wire;

pub use database::Database;
pub use native::{Handle, Native};
pub use net::Message;
pub use proc::{Command, Proc, Process, Screen, Shown, SystemProc};
pub use read::Read;
pub use state::State;
pub use web::{HttpRequest, HttpResponse};

use clock::{Clock, SystemWall};
use inner::{Identity, Inner};
use state::Network;
use wire::Sender;

/// An error that prevents a kernel from starting.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The WebAssembly engine cannot run on this host, or its epoch thread cannot be spawned.
    #[error("failed to create the WebAssembly engine")]
    Engine(#[source] &'static (dyn std::error::Error + Send + Sync)),
    /// The kernel's state directory cannot be created.
    #[error("failed to create the kernel's state directory")]
    State(#[source] io::Error),
}

/// The directories where a kernel stores its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Directories {
    /// The directory that a component connected for the host's files sees at `/`, and that store
    /// paths are relative to: `/` on a host.
    pub root: PathBuf,
    /// The directory containing each component's `/state`, by component name. The kernel's own
    /// files, including its declaration, are under `kernel`'s directory.
    pub state: PathBuf,
}

/// A running kernel. Clones share the kernel, which stops each of its components once the last
/// clone is dropped.
#[derive(Clone)]
pub struct Kernel {
    inner: Arc<Inner>,
    /// The kernel's own tasks: handling its endpoint's arrivals and its work with the database.
    /// They are aborted once the last clone is dropped.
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

    /// Returns a builder for the operator's kernel of the locket `name`, whose key is `locket`
    /// and whose relay, if it has one, is `relay`. The kernel runs `components`, the components
    /// the command runs, each with its settings given as values, and its own component `kernel`,
    /// whatever declaration it applies. The declarations it applies decide its membership, where a
    /// request to any other component is sent, and admit the requests of its components. Its own component, `kernel`, acts as the operator,
    /// and every other acts as itself at the operator's site, with keys derived from the seed of
    /// the site [`OPERATOR`](schema::OPERATOR). `endpoint` must be bound with the locket's key.
    pub fn operator(
        name: Name,
        locket: Seed<Locket>,
        relay: Option<RelayUrl>,
        components: impl IntoIterator<Item = (Name, Component)>,
        endpoint: net::Endpoint,
        directories: Directories,
    ) -> Builder {
        let identity = Identity::operator(name, locket, relay);
        let components = components.into_iter().collect();
        Builder::new(identity, Some(components), endpoint, directories)
    }

    /// Stores the declaration `signed` if its envelope is signed with the locket's key, names its
    /// body, and its serial is greater than the newest serial the kernel has stored, and applies
    /// it if the kernel reads its format.
    /// Passing the newest stored declaration again has no effect.
    ///
    /// # Errors
    ///
    /// Returns [`schema::Error::Reject`] if the signature is not from the locket's key, the body
    /// is not the declaration the envelope names, or the serial is not greater than the stored
    /// serial.
    pub fn declare(&self, signed: Signed) -> Result<()> {
        self.inner.declare(signed)
    }

    /// Returns the declaration the kernel applies, or `None` before it has one.
    pub fn declaration(&self) -> Option<Arc<Declaration>> {
        self.inner.declaration()
    }

    /// Returns the native component `name`, if one of type `N` is registered under it
    /// ([`Builder::native`]).
    pub fn native<N: Native>(&self, name: &Name) -> Option<&N> {
        let native: &dyn std::any::Any = &**self.inner.natives.get(name)?;
        native.downcast_ref()
    }

    /// Returns the database as the component `component` of this kernel reaches it.
    pub fn database(&self, component: &Name) -> Database {
        Database::new(&self.inner, component)
    }

    /// Returns the time of the kernel's wall clock, which each native component reads
    /// ([`Handle::now`]).
    pub fn now(&self) -> std::time::SystemTime {
        std::time::UNIX_EPOCH + HostWallClock::now(&self.inner.clock)
    }

    /// Sends `request` as the component `sender` of this kernel to `target`, on this kernel if
    /// `host` is `None`, otherwise on the kernel of `host`. Returns the response, which is the
    /// `ok` value of the function's `result<_, error>`.
    ///
    /// # Errors
    ///
    /// Returns the function's `error`. Returns [`schema::Error::Retry`] if the kernel has no
    /// declaration or the target is unreachable, and [`schema::Error::Reject`] if the declaration
    /// does not connect the caller for the request or the response does not match its type.
    pub async fn request<R: Request>(
        &self,
        sender: &Name,
        host: Option<&Name>,
        target: &Name,
        request: impl Into<Message<R>>,
    ) -> Result<Message<R::Response>> {
        let sender = Sender::Component(sender.clone());
        let head = (self.inner).head(sender, target.clone(), R::INTERFACE, R::FUNCTION);
        let request = request.into().map(|value| schema::encode(&value));
        let response = self.inner.send(head, host, request).await?;
        Ok(response.try_map(|value| schema::decode(&value))?)
    }

    /// Answers the call that a program of `user`, a user of the kernel's host, makes on
    /// `connection` ([`net::local`]): a [`Call`](schema::wire::Call), which the kernel makes as the
    /// user if the declaration gives the host the user and connects the user for it. The caller of
    /// this function vouches that the program runs as the user. Returns once the program closes the
    /// connection.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Line::answer`](net::local::Line::answer), for a connection that
    /// carries no call. A call that is refused is answered so.
    pub async fn answer<C>(&self, user: UserName, connection: C) -> net::Result<()>
    where
        C: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        self.inner.answer(user, connection).await
    }

    /// Stops the kernel, as if its machine were powered off. Each running instance ends, and its
    /// requests in flight fail with [`schema::Error::Retry`]. The endpoint leaves the network, and
    /// everything in flight to or from it ends with an error. Each native component is closed.
    /// The kernel's directories are kept.
    pub async fn stop(self) {
        self.inner.stop();
        self.inner.endpoint.close().await;
        for native in self.inner.natives.values() {
            native.close().await;
        }
    }
}

/// A builder for a [`Kernel`].
#[must_use]
pub struct Builder {
    identity: Identity,
    /// The components the operator's kernel runs besides the native ones, or `None` for a host's
    /// kernel, which derives what it runs from each declaration it applies.
    operator: Option<BTreeMap<Name, Component>>,
    endpoint: net::Endpoint,
    directories: Directories,
    release: Option<PathBuf>,
    proc: Arc<dyn Proc>,
    /// The kernel's single clock.
    clock: Clock,
    /// The seed that every random value of the kernel and its components is derived from: each
    /// component's WASI randomness. Taken from the operating system's randomness if none is
    /// given.
    seed: [u8; 32],
    /// What defines `wasi:sockets` for a component connected for it ([`Builder::network`]).
    network: Option<Box<Network>>,
    /// What each [`Read`] of a component is passed to ([`Builder::reads`]).
    reads: Option<read::Reads>,
    /// Takes each line the components write.
    output: Output,
    /// Whether the kernel's work runs in the order its runtime polls each task
    /// ([`Builder::ordered`]).
    ordered: bool,
    /// What creates each native component, by name.
    natives: BTreeMap<Name, native::New>,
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
    /// Returns a builder for the kernel identified by `identity` that runs `operator` and the
    /// native components registered with it, or what each declaration it applies assigns to its
    /// host if `operator` is `None`, with a host's defaults.
    fn new(
        identity: Identity,
        operator: Option<BTreeMap<Name, Component>>,
        endpoint: net::Endpoint,
        directories: Directories,
    ) -> Builder {
        Builder {
            identity,
            operator,
            endpoint,
            directories,
            release: None,
            proc: Arc::new(SystemProc),
            clock: Clock::new(SystemWall),
            seed: system_seed(),
            network: None,
            reads: None,
            output: Arc::new(print),
            ordered: false,
            natives: BTreeMap::new(),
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

    /// Runs the host's programs, for each component connected for them, through `proc`.
    pub fn proc(self, proc: impl Proc) -> Builder {
        Builder {
            proc: Arc::new(proc),
            ..self
        }
    }

    /// Reads the wall time from `wall` instead of the system's wall clock. The kernel has a single
    /// clock, which its instances read as `wasi:clocks`, `database` uses to timestamp events, and
    /// tokens use as their issue time. Its wall time comes from `wall`, and its monotonic time is
    /// tokio's time, which every timer of the kernel and each wait in an instance's `wasi:clocks`
    /// waits on.
    pub fn clock(self, wall: impl HostWallClock + Sync + 'static) -> Builder {
        Builder {
            clock: Clock::new(wall),
            ..self
        }
    }

    /// Derives every random value of the kernel and its components from `seed` instead of the
    /// operating system's randomness: each component's WASI randomness, derived from the seed,
    /// the kernel and the component's name, and each native component's seed.
    pub fn seed(self, seed: u64) -> Builder {
        Builder {
            seed: blake3::derive_key("locket 2026-12-11 kernel seed", &seed.to_le_bytes()),
            ..self
        }
    }

    /// Has `network` define functions of `wasi:sockets` in place of wasmtime-wasi's, which use the
    /// host's network. It is given the linker of each component, with each of the two interfaces that
    /// the component is connected for, and may define some of the interface's functions. Where it
    /// defines a resource, a component that calls a function of it which `network` leaves out does
    /// not link.
    pub fn network(
        self,
        network: impl Fn(&mut Linker<State>, &Interface) -> wasmtime::Result<()> + Send + Sync + 'static,
    ) -> Builder {
        Builder {
            network: Some(Box::new(network)),
            ..self
        }
    }

    /// Passes to `seen` what the kernel's components read from the internet: the response to each
    /// `GET` request that one sends through `wasi:http/client`. Its body is read whole before the
    /// component receives it.
    pub fn reads(self, seen: impl Fn(Read) + Send + Sync + 'static) -> Builder {
        Builder {
            reads: Some(read::Reads(Arc::new(seen))),
            ..self
        }
    }

    /// Gives each line that a component writes to its standard output or error, and why each of its
    /// instances ended, to `output` with the component's name, instead of to this process's
    /// standard error as `<component>: <line>`.
    pub fn output(self, output: impl Fn(&Name, &str) + Send + Sync + 'static) -> Builder {
        Builder {
            output: Arc::new(output),
            ..self
        }
    }

    /// Runs the kernel's work in the order its runtime polls each task, as a simulation on a
    /// single-threaded runtime needs: each file operation of a guest runs in place, and a guest
    /// continues past each epoch without yielding, so no thread and no operating system timer
    /// changes the order of its tasks. Otherwise each file operation of a guest runs on tokio's
    /// blocking threads, and a guest yields its worker at each epoch.
    pub fn ordered(self) -> Builder {
        Builder {
            ordered: true,
            ..self
        }
    }

    /// Registers the native component `name`, which `new` creates as the kernel starts, from the
    /// handle through which it reaches the kernel, and which handles each request whose target is
    /// `name`.
    pub fn native<N: Native>(
        mut self,
        name: Name,
        new: impl FnOnce(Handle) -> N + Send + 'static,
    ) -> Builder {
        let new: native::New = Box::new(|kernel| Arc::new(new(kernel)));
        self.natives.insert(name, new);
        self
    }

    /// Starts the kernel: creates each native component, starts accepting on its endpoint,
    /// applies its stored declaration, and runs the components the declaration assigns.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the engine or the state directory cannot be created.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime.
    pub async fn start(self) -> std::result::Result<Kernel, Error> {
        engine::create().map_err(Error::Engine)?;
        let inner = Inner::start(self).await?;
        let weak = Arc::downgrade(&inner);
        let database = Database::new(&inner, &schema::native::KERNEL);
        let mut tasks = vec![
            tokio::spawn(wire::accept(weak.clone(), inner.endpoint.clone())),
            tokio::spawn(own::read(
                weak.clone(),
                database.clone(),
                inner.watch_stored(),
            )),
        ];
        // A host's kernel publishes its status.
        if inner.identity.host().is_some() {
            let changed = inner.changed.clone();
            tasks.push(tokio::spawn(own::publish_status(weak, changed, database)));
        }
        Ok(Kernel {
            inner,
            _tasks: tasks.into_iter().map(AbortOnDropHandle::new).collect(),
        })
    }
}

/// Takes each line that a component writes.
type Output = Arc<dyn Fn(&Name, &str) + Send + Sync>;

/// Writes `line`, which `component` wrote, to this process's standard error, whole. A line that
/// cannot be written is lost: no component waits or fails for its output.
fn print(component: &Name, line: &str) {
    drop(io::stderr().write_all(format!("{component}: {line}\n").as_bytes()));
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

/// Runs the blocking function `f` on the calling task's thread and returns its result. On a
/// multi-threaded runtime, the thread's other tasks are first moved to another worker
/// ([`tokio::task::block_in_place`]). On a single-threaded runtime, which cannot move them, and
/// outside a runtime, it runs in place.
pub fn blocking<T>(f: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};

    match Handle::try_current().map(|handle| handle.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(f),
        _ => f(),
    }
}
