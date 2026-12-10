//! The kernel: the one native program on a host, and a library in the command.
//!
//! A kernel is the [`runtime`] joined to the other kernels by a [`net::Endpoint`], and to the
//! native components: `log`, its store under the kernel's state; `blob`, the kernel's store,
//! which holds the components of its release; and, on a host, `ssh`, whose sshd the kernel's
//! programs run, with the keys the host's seed derives. [`Builder::start`] is the one way a
//! kernel is made: `locket-kernel` on a host, the operator's in the command, and the test
//! locket's each start theirs so, with what differs between their machines.
//!
//! A host's kernel ([`Kernel::host`]) runs what the declaration places on its host, and
//! publishes its status and its components' diagnostics. The operator's ([`Kernel::operator`])
//! runs the components it is built with, acting as the operator, and writes its components'
//! standard error to this process's. Each applies the newest signed declaration, handed to it or
//! published on `locket:declaration`, and keeps it on disk.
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

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use identity::{Credential, EndpointId, Host, Locket, Seed};
use schema::declaration::{Component, Declaration, Signed};
use schema::kernel::{Diagnostic, Status};
use schema::native::{self, Request};
use schema::{Name, Placement, Principal, Result};
use tokio::sync::mpsc;
use tokio_util::task::AbortOnDropHandle;

mod join;
mod own;
#[cfg(feature = "test-utils")]
pub mod test;
mod wire;

pub use runtime::{
    Clock, Command, Directories, Message, Pipe, Proc, Process, SystemClock, SystemProc,
};

/// What a kernel fails to start at.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The kernel's state directory is not made.
    #[error("failed to make the kernel's state directory")]
    State(#[source] io::Error),
    /// `blob`'s store does not open.
    #[error("failed to open `blob`'s store")]
    Blob(#[source] io::Error),
    /// The release is not added to `blob`'s store.
    #[error("failed to add the release to `blob`'s store")]
    Release(#[source] io::Error),
    /// `ssh`'s files are not written.
    #[error("failed to write `ssh`'s files")]
    Ssh(#[source] ssh::Error),
}

/// Adds a native component to the runtime's builder, made with the runtime's kernel.
type Make = Box<dyn FnOnce(runtime::Builder) -> runtime::Builder + Send>;

/// Who a kernel is.
enum Who {
    /// The kernel of the host whose credential this is.
    Host(Credential<Host>),
    /// The operator's kernel of the locket `name`, running `components`.
    Operator {
        name: Name,
        seed: Seed<Locket>,
        components: BTreeMap<Name, Component>,
    },
}

/// The builder of a [`Kernel`].
#[must_use]
pub struct Builder {
    who: Who,
    endpoint: net::Endpoint,
    directories: Directories,
    release: Option<PathBuf>,
    proc: Arc<dyn Proc>,
    clock: Arc<dyn Clock>,
    /// Where `blob` keeps its store: on disk under the kernel's state where `None`.
    room: Option<blob::Room>,
    /// How often `blob`'s collector sweeps.
    collect: Duration,
    /// The native components a test supplies.
    natives: Vec<Make>,
    seed: Option<u64>,
    #[cfg(feature = "test-utils")]
    vendors: Option<BTreeMap<String, runtime::Vendor>>,
    /// Whether each diagnostic is also written to this process's standard error.
    stderr: bool,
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

/// A kernel, running. Clones share the kernel: it stops each component it runs once the last is
/// dropped.
#[derive(Clone)]
pub struct Kernel {
    runtime: runtime::Running,
    /// The log, as the kernel's principal reaches it.
    log: log::Log,
    /// `log`, whose store closes as the kernel stops, and `blob`, as the test locket reaches
    /// them.
    natives: (log::Component, blob::Component),
    /// The endpoint it reaches the other kernels on.
    endpoint: net::Endpoint,
    /// The kernel's own tasks with the log, aborted once the last clone is dropped.
    _tasks: Arc<Vec<AbortOnDropHandle<()>>>,
}

impl fmt::Debug for Kernel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Kernel")
            .field("runtime", &self.runtime)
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
        Builder::new(Who::Host(credential), endpoint, directories)
    }

    /// Returns the builder of the operator's kernel of the locket `name`, whose key is
    /// `locket`, which runs `components`, each with its settings as values, whatever the
    /// declaration states; it and they act as the operator. `endpoint` is bound under the
    /// locket's key.
    pub fn operator(
        name: Name,
        locket: Seed<Locket>,
        components: impl IntoIterator<Item = (Name, Component)>,
        endpoint: net::Endpoint,
        directories: Directories,
    ) -> Builder {
        let who = Who::Operator {
            name,
            seed: locket,
            components: components.into_iter().collect(),
        };
        Builder::new(who, endpoint, directories)
    }

    /// Stops the kernel, as its machine powered off: its endpoint leaves the network and what
    /// is in flight to or from it ends with an error, and its log's store closes. It runs
    /// nothing once this and its clones are dropped; its directories stay.
    pub async fn stop(self) {
        drop(self.runtime.stop());
        self.endpoint.close().await;
        self.natives.0.close().await;
    }

    /// Returns the kernel's endpoint id.
    pub fn id(&self) -> EndpointId {
        self.runtime.id()
    }

    /// Applies `signed` where the locket's key signed it and its serial is above the one the
    /// kernel keeps, and keeps it on disk. The declaration kept, handed again, changes nothing.
    ///
    /// # Errors
    ///
    /// Returns [`schema::Error::Reject`] where the signature is not the locket key's, or the
    /// serial is not above the one kept.
    pub fn declare(&self, signed: Signed) -> Result<()> {
        self.runtime.declare(signed)
    }

    /// Returns the declaration the kernel applies, or `None` before it has one.
    pub fn declaration(&self) -> Option<Arc<Declaration>> {
        self.runtime.declaration()
    }

    /// Returns what the kernel runs.
    pub fn status(&self) -> Status {
        self.runtime.status()
    }

    /// Returns the log, as the kernel's principal reaches it.
    pub fn log(&self) -> &log::Log {
        &self.log
    }

    /// Delivers `request` to `component`: of this kernel where `host` is `None`, or of the
    /// kernel of `host`. Returns the response: the `ok` of the function's `result<_, error>`.
    ///
    /// # Errors
    ///
    /// Returns the function's `error`; [`schema::Error::Retry`] where the target is unreachable,
    /// and [`schema::Error::Reject`] where the request is not admitted, or the response is not
    /// of its type.
    pub async fn request<R: Request>(
        &self,
        host: Option<&Name>,
        component: &Name,
        request: impl Into<Message<R>>,
    ) -> Result<Message<R::Response>> {
        let sender = Name::from_static(native::KERNEL);
        self.runtime
            .request(&sender, host, component, request)
            .await
    }
}

impl Builder {
    /// Returns the builder of the kernel `who` is, with the defaults of a host.
    fn new(who: Who, endpoint: net::Endpoint, directories: Directories) -> Builder {
        Builder {
            who,
            endpoint,
            directories,
            release: None,
            proc: Arc::new(SystemProc),
            clock: Arc::new(SystemClock::new()),
            room: None,
            collect: blob::COLLECT,
            natives: Vec::new(),
            seed: None,
            #[cfg(feature = "test-utils")]
            vendors: None,
            stderr: false,
        }
    }

    /// Holds the components of the release in `directory`, each `<name>/component.wasm`, in the
    /// kernel's store from the start.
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

    /// Takes the time from `clock`, which the components' WASI clocks and `blob` read.
    pub fn clock(self, clock: impl Clock) -> Builder {
        Builder {
            clock: Arc::new(clock),
            ..self
        }
    }

    /// Keeps `blob`'s store in memory, where it pulls nothing: the kernel opens no store on disk
    /// and takes no lock there, so any number of such kernels run beside one another.
    pub fn memory(self) -> Builder {
        Builder {
            room: Some(blob::Room::Memory(0)),
            ..self
        }
    }

    /// Returns the endpoint the kernel would answer on, and starts nothing: what [`call`] sends
    /// on.
    pub fn into_endpoint(self) -> net::Endpoint {
        self.endpoint
    }

    /// Keeps `blob`'s store in `room`, in place of on disk under the kernel's state.
    #[cfg(feature = "test-utils")]
    pub fn room(self, room: blob::Room) -> Builder {
        Builder {
            room: Some(room),
            ..self
        }
    }

    /// Answers each request of a component's `wasi:http/client` its grant allows in this
    /// process: one to a host of `vendors` by its stand-in, and any other refused, in place of
    /// the internet.
    #[cfg(feature = "test-utils")]
    pub fn vendors(self, vendors: BTreeMap<String, runtime::Vendor>) -> Builder {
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

    /// Starts the kernel: opens `log`, `blob` with the release, and on a host `ssh`; answers its
    /// endpoint; applies the declaration it keeps; and runs what it places.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] where a native component or the state directory is not made.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime.
    pub async fn start(self) -> std::result::Result<Kernel, Error> {
        let Builder {
            who,
            endpoint,
            directories,
            release,
            proc,
            clock,
            room,
            collect,
            natives,
            seed,
            #[cfg(feature = "test-utils")]
            vendors,
            stderr,
        } = self;
        let state = directories.state.clone();
        let closing = endpoint.clone();
        let blob_slot = Arc::new(OnceLock::new());
        let wire = wire::Wire {
            endpoint: endpoint.clone(),
            blob: blob_slot.clone(),
        };
        let (builder, host, keys) = match who {
            Who::Host(credential) => {
                let keys = ssh::Keys::from(credential.seed());
                let host = credential.names().host.clone();
                let builder = runtime::Kernel::host(credential, wire, directories);
                (builder, Some(host), Some(keys))
            }
            Who::Operator {
                name,
                seed,
                components,
            } => {
                let builder = runtime::Kernel::operator(name, seed, components, wire, directories);
                (builder, None, None)
            }
        };
        let builder = builder.proc(proc.clone()).clock(clock.clone());
        let handle = builder.kernel();
        let log = log::Component::new(
            host.clone(),
            state.join(native::LOG),
            now,
            join::Peers(handle.clone()),
            join::Instances(handle.clone()),
        );
        let room = room.unwrap_or_else(|| blob::Room::Disk(state.join(native::BLOB)));
        let pull = wire::Pull {
            runtime: handle.clone(),
            endpoint,
        };
        let blob_principal = host.clone().map_or(Principal::Operator, |host| {
            Principal::Component(Placement {
                component: Name::from_static(native::BLOB),
                host,
            })
        });
        let blob = blob::Component::open(
            host.clone(),
            log.log(blob_principal),
            pull,
            room,
            join::Clock(clock),
            collect,
        )
        .await
        .map_err(Error::Blob)?;
        if let Some(release) = &release {
            blob.release(release).await.map_err(Error::Release)?;
        }
        drop(blob_slot.set(blob.clone()));
        let mut builder = builder
            .handler(join::LogNative(log.clone()))
            .native(join::BlobNative(blob.clone()))
            .store(join::BlobNative(blob.clone()));
        if let Some(keys) = &keys {
            let server = ssh::Server::new(state.join(native::SSH), keys, join::Programs(proc));
            builder = builder.handler(join::SshNative(server.map_err(Error::Ssh)?));
        }
        for make in natives {
            builder = make(builder);
        }
        if let Some(seed) = seed {
            builder = builder.seed(seed);
        }
        #[cfg(feature = "test-utils")]
        if let Some(vendors) = vendors {
            builder = builder.vendors(vendors);
        }
        let (lines, published) = mpsc::unbounded_channel();
        let echoed = stderr || host.is_none();
        builder = builder.diagnostics(move |diagnostic: Diagnostic| {
            if echoed {
                let Diagnostic {
                    host,
                    component,
                    line,
                } = &diagnostic;
                eprintln!("{host}/{component}: {line}");
            }
            drop(lines.send(diagnostic));
        });
        let (told_log, told_blob) = (log.clone(), blob.clone());
        builder = builder.applies(move |declaration| {
            told_log.apply(declaration);
            told_blob.apply(declaration);
        });
        let runtime = builder.start().map_err(Error::State)?;
        let own = runtime
            .principal(&Name::from_static(native::KERNEL))
            .expect("a kernel started runs");
        let kernel_log = log.log(own);
        let mut tasks = vec![tokio::spawn(own::read(handle.clone(), kernel_log.clone()))];
        if host.is_some() {
            tasks.push(tokio::spawn(own::publish_status(
                handle,
                kernel_log.clone(),
            )));
            tasks.push(tokio::spawn(own::publish_diagnostics(
                published,
                kernel_log.clone(),
            )));
        }
        Ok(Kernel {
            runtime,
            log: kernel_log,
            natives: (log, blob),
            endpoint: closing,
            _tasks: Arc::new(tasks.into_iter().map(AbortOnDropHandle::new).collect()),
        })
    }
}

/// Sends `request` to the component `target` of the kernel `peer` over `endpoint`, as a kernel's
/// own `kernel` sends it, with no kernel running: from an endpoint under the locket's key, the
/// operator's request. Returns the response: the `ok` of the function's `result<_, error>`.
///
/// # Errors
///
/// Returns the function's `error`; [`schema::Error::Retry`] where `peer` is unreachable, and
/// [`schema::Error::Reject`] where the request is not admitted, or the response is not of its
/// type.
pub async fn call<R: Request>(
    endpoint: &net::Endpoint,
    peer: EndpointId,
    target: &Name,
    request: impl Into<Message<R>>,
) -> Result<Message<R::Response>> {
    let Message { value, streams } = request.into();
    let head = runtime::Head {
        sender: Name::from_static(native::KERNEL),
        target: target.clone(),
        interface: R::INTERFACE.to_owned(),
        function: R::FUNCTION.to_owned(),
    };
    let wire = wire::Wire {
        endpoint: endpoint.clone(),
        blob: Arc::new(OnceLock::new()),
    };
    let message = Message {
        value: schema::encode(&value),
        streams,
    };
    let answer = runtime::Wire::call(&wire, peer, head, message).await?;
    Ok(Message {
        value: schema::decode(&answer.value)?,
        streams: answer.streams,
    })
}

/// Returns the milliseconds since the Unix epoch.
fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}
