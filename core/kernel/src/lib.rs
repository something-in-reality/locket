//! The kernel: the only native program on a host. It runs the components that the host's system
//! has, and delivers each request of a caller to the component that answers it, here or on another
//! host, if the newest declaration admits it.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::sync::Arc;

use identity::{Credential, Host};
use schema::Request;
use schema::declaration::{Declaration, Signed};
use schema::{Interface, Name, Result, UserName};
use tokio_util::task::AbortOnDropHandle;
use wasmtime::component::Linker;
use wasmtime_wasi::HostWallClock;

mod bindings;
mod clock;
mod codec;
mod component;
mod database;
mod engine;
#[cfg(test)]
mod fixture;
mod inner;
mod instance;
mod kept;
mod link;
mod names;
mod native;
mod own;
mod pipe;
mod refused;
mod routes;
mod setting;
mod signer;
mod state;
mod stored;
mod user;
mod web;
mod wire;

pub use component::{Component, DIRECTORY, WASM};
pub use database::{Database, WAITS};
pub use native::{Handle, Native};
pub use net::{Body, Message, body_of, items_of};
pub use state::State;
pub use web::{HttpRequest, HttpResponse};

use clock::{Clock, SystemWall};
use inner::{Identity, Inner};
use state::Network;
use wire::Sender;

/// An error that prevents a kernel from starting, or a component from loading.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("failed to create the WebAssembly engine")]
    Engine(#[source] &'static (dyn std::error::Error + Send + Sync)),
    #[error("failed to create the kernel's state directory")]
    State(#[source] io::Error),
    #[error("failed to read the components of the host's system")]
    Installed(#[source] io::Error),
    #[error("the component does not load: {0}")]
    Component(String),
}

/// The directories where a kernel stores its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Directories {
    /// What a component that is `root` sees at `/`, below which the kernel finds the components of the
    /// host's system: `/` on a host.
    pub root: PathBuf,
    /// Each component's `/state`, by component name. The kernel's own files are under `kernel`.
    pub state: PathBuf,
}

/// A running kernel. Clones share it, and it stops once the last one is dropped.
#[derive(Clone)]
pub struct Kernel {
    inner: Arc<Inner>,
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
    /// other kernels through `endpoint` and stores its files in `directories`.
    pub fn host(
        credential: Credential<Host>,
        endpoint: net::Endpoint,
        directories: Directories,
    ) -> Builder {
        Builder::new(Identity(credential), endpoint, directories)
    }

    /// Hands the kernel `signed`, which it stores and runs if it is newer than the one it stores,
    /// and the locket's key signed it, or a host that has the user who deployed it in the one it
    /// runs.
    pub fn declare(&self, signed: Signed) -> Result<()> {
        self.inner.declare(vec![signed]).map(drop)
    }

    /// Has the kernel run the components of the host's system as it is now: a new version of one starts
    /// beside the old, and takes over once it runs.
    pub fn reload(&self) -> io::Result<()> {
        self.inner.reload()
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
    /// `host` is `None`, otherwise on the kernel of `host`.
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
        let host = host.unwrap_or(self.inner.identity.host());
        let response = self.inner.send(head, host, request).await?;
        Ok(response.try_map(|value| schema::decode(&value))?)
    }

    /// Answers the call `incoming` that a program makes as `user`: the caller of this function
    /// has made sure that the program runs as them. Returns once the call is over, or why none came.
    pub async fn answer(&self, user: UserName, incoming: net::local::Incoming) -> net::Result<()> {
        self.inner.answer(user, incoming).await
    }

    /// Stops the kernel, as if its machine were powered off.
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
    endpoint: net::Endpoint,
    directories: Directories,
    format: u32,
    clock: Clock,
    seed: [u8; 32],
    network: Option<Box<Network>>,
    output: Output,
    ordered: bool,
    natives: BTreeMap<Name, native::New>,
}

impl fmt::Debug for Builder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Builder")
            .field("endpoint", &self.endpoint)
            .field("directories", &self.directories)
            .finish_non_exhaustive()
    }
}

impl Builder {
    fn new(identity: Identity, endpoint: net::Endpoint, directories: Directories) -> Builder {
        Builder {
            identity,
            endpoint,
            directories,
            format: 0,
            clock: Clock::new(SystemWall),
            seed: system_seed(),
            network: None,
            output: Arc::new(print),
            ordered: false,
            natives: BTreeMap::new(),
        }
    }

    /// Has the kernel run the declarations of `format`, those that its own release makes.
    pub fn format(self, format: u32) -> Builder {
        Builder { format, ..self }
    }

    /// Reads the wall time from `wall` instead of the system's wall clock. The monotonic time is
    /// tokio's.
    pub fn clock(self, wall: impl HostWallClock + Sync + 'static) -> Builder {
        Builder {
            clock: Clock::new(wall),
            ..self
        }
    }

    /// Derives every random value of the kernel and its components from `seed` instead of the
    /// operating system's randomness.
    pub fn seed(self, seed: u64) -> Builder {
        Builder {
            seed: blake3::derive_key("locket 2026-12-11 kernel seed", &seed.to_le_bytes()),
            ..self
        }
    }

    /// Has `network` define functions of `wasi:sockets` in place of wasmtime-wasi's, which use the
    /// host's network. A component that calls a function which
    /// `network` leaves out, of a resource that it defines, does not link.
    pub fn network(
        self,
        network: impl Fn(&mut Linker<State>, &Interface) -> wasmtime::Result<()> + Send + Sync + 'static,
    ) -> Builder {
        Builder {
            network: Some(Box::new(network)),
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
    /// single-threaded runtime needs: a guest's file operations run in place, and it does not yield
    /// its worker at an epoch.
    pub fn ordered(self) -> Builder {
        Builder {
            ordered: true,
            ..self
        }
    }

    /// Registers the native component `name`, which `new` creates as the kernel starts.
    pub fn native<N: Native>(
        mut self,
        name: Name,
        new: impl FnOnce(Handle) -> N + Send + 'static,
    ) -> Builder {
        let new: native::New = Box::new(|kernel| Arc::new(new(kernel)));
        self.natives.insert(name, new);
        self
    }

    /// Starts the kernel, which runs the components of the host's system once it has a declaration that
    /// lists the host.
    pub async fn start(self) -> std::result::Result<Kernel, Error> {
        engine::create().map_err(Error::Engine)?;
        let inner = Inner::start(self).await?;
        let weak = Arc::downgrade(&inner);
        inner.endpoint.serve(wire::Calls(weak.clone()));
        let database = Database::new(&inner, &schema::native::KERNEL);
        let tasks = [
            tokio::spawn(own::hand(weak.clone(), inner.watch_stored())),
            tokio::spawn(own::relay(
                inner.endpoint.clone(),
                inner.watch_declaration(),
            )),
            tokio::spawn(own::publish(weak, database)),
        ];
        Ok(Kernel {
            inner,
            _tasks: Arc::new(tasks.map(AbortOnDropHandle::new)),
        })
    }
}

/// Takes each line that a component writes.
type Output = Arc<dyn Fn(&Name, &str) + Send + Sync>;

/// A line that cannot be written is lost: no component waits or fails for its output.
fn print(component: &Name, line: &str) {
    drop(io::stderr().write_all(format!("{component}: {line}\n").as_bytes()));
}

fn system_seed() -> [u8; 32] {
    let mut seed = [0; 32];
    getrandom::fill(&mut seed).expect("the operating system's random source fills 32 bytes");
    seed
}

/// Runs the blocking function `f` in place, once a multi-threaded runtime has moved the thread's
/// other tasks to another worker.
pub(crate) fn blocking<T>(f: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};

    match Handle::try_current().map(|handle| handle.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(f),
        _ => f(),
    }
}
