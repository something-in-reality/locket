//! The kernel: the one native program on a host, and a library in the command.
//!
//! A kernel is the [`runtime`] joined to the other kernels by a [`net::Endpoint`], and to the
//! native components every host runs: `log`, its store under the kernel's state; `blob`, the
//! host's store, which holds the components of the kernel's release; and `ssh`, whose sshd the
//! kernel's programs run, with the keys the host's seed derives. [`Builder::start`] is the one
//! way a kernel is made: `locket-kernel` on a host, the command, and the test locket each start
//! theirs so, with what differs between their machines.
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
//! let kernel = Kernel::builder(credential, endpoint, directories)
//!     .release(release)
//!     .start()
//!     .await?;
//! # Ok(())
//! # }
//! ```

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use identity::{Credential, EndpointId, Host};
use schema::declaration::{Declaration, Signed};
use schema::kernel::Status;
use schema::native::{self, Request};
use schema::{Name, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncWrite};

#[cfg(feature = "test-utils")]
pub mod test;
mod wire;

pub use runtime::{Clock, Directories, Function, Message, Native, Proc};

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

/// The builder of a host's [`Kernel`].
#[must_use]
pub struct Builder {
    credential: Credential<Host>,
    endpoint: net::Endpoint,
    directories: Directories,
    release: Option<PathBuf>,
    proc: Arc<dyn Proc>,
    clock: Arc<dyn Clock>,
    natives: Vec<Make>,
    /// Where `blob` keeps its store: on disk under the kernel's state where `None`.
    room: Option<blob::Room>,
    /// How often `blob`'s collector sweeps.
    collect: Duration,
    #[cfg(feature = "test-utils")]
    seed: Option<u64>,
    #[cfg(feature = "test-utils")]
    vendors: Option<std::collections::BTreeMap<String, runtime::test::Vendor>>,
    #[cfg(feature = "test-utils")]
    stderr: bool,
}

impl fmt::Debug for Builder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Builder")
            .field("host", &self.credential.names().host)
            .field("endpoint", &self.endpoint)
            .field("directories", &self.directories)
            .field("release", &self.release)
            .finish_non_exhaustive()
    }
}

/// A host's kernel, running. Clones share the kernel: it stops each component it runs once the
/// last is dropped.
#[derive(Clone)]
pub struct Kernel {
    runtime: runtime::Running,
    log: log::native::Component,
    #[cfg(feature = "test-utils")]
    blob: blob::Component,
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
    /// kernels through `endpoint` and keeps its files in `directories`.
    pub fn builder(
        credential: Credential<Host>,
        endpoint: net::Endpoint,
        directories: Directories,
    ) -> Builder {
        Builder {
            credential,
            endpoint,
            directories,
            release: None,
            proc: Arc::new(runtime::proc::System),
            clock: Arc::new(runtime::clock::System::new()),
            natives: Vec::new(),
            room: None,
            collect: blob::COLLECT,
            #[cfg(feature = "test-utils")]
            seed: None,
            #[cfg(feature = "test-utils")]
            vendors: None,
            #[cfg(feature = "test-utils")]
            stderr: false,
        }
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

    /// Applies `signed` as [`Kernel::declare`] does, without keeping it: the kernel runs it
    /// until another is applied.
    ///
    /// # Errors
    ///
    /// As [`Kernel::declare`].
    pub fn apply(&self, signed: Signed) -> Result<()> {
        self.runtime.apply(signed)
    }

    /// Returns the declaration the kernel applies, or `None` before it has one.
    pub fn declaration(&self) -> Option<Arc<Declaration>> {
        self.runtime.declaration()
    }

    /// Returns what the kernel runs.
    pub fn status(&self) -> Status {
        self.runtime.status()
    }

    /// Sends `request` from the component `sender` of this host to the component the declaration
    /// routes `sender`'s import of the request's interface to: on `host`, or on the host the
    /// declaration chooses. Returns the response.
    ///
    /// # Errors
    ///
    /// Returns [`schema::Error::Retry`] where the kernel holds no declaration or the target is
    /// unreachable, and [`schema::Error::Reject`] where no route binds the import, the target
    /// refuses the request, or the response is not of its type.
    pub async fn request<R: Request>(
        &self,
        sender: &str,
        host: Option<&Name>,
        request: impl Into<Message<R>>,
    ) -> Result<Message<R::Response>> {
        self.runtime.request(sender, host, request).await
    }

    /// Calls `function` with `params` from the component `sender` of this host: on `host`, or on
    /// the host the declaration chooses. Returns its results, a `result<_, error>` where the
    /// function answers one.
    ///
    /// # Errors
    ///
    /// As [`Kernel::request`], and [`schema::Error::Reject`] where the declaration states no
    /// component `function.component`.
    pub async fn call<P: Serialize, R: DeserializeOwned>(
        &self,
        sender: &str,
        function: Function<'_>,
        host: Option<&Name>,
        params: impl Into<Message<P>>,
    ) -> Result<Message<R>> {
        self.runtime.call(sender, function, host, params).await
    }

    /// Opens a session with the sshd of the host `host`, sent as the component `locket`: the
    /// request's stream and the response's, as one stream.
    ///
    /// # Errors
    ///
    /// [`ssh::Error::Open`] where the request is refused or not answered.
    pub async fn ssh(
        &self,
        host: &str,
    ) -> ssh::Result<impl AsyncRead + AsyncWrite + Unpin + Send + 'static + use<>> {
        ssh::open(&self.runtime, host).await
    }

    /// Returns the log, as this host reaches it.
    pub fn log(&self) -> log::Log {
        self.log.log()
    }
}

impl Builder {
    /// Holds the components of the release in `directory`, each `<name>/component.wasm`, in the
    /// host's store from the start.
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

    /// Runs `native` as the native component it names.
    pub fn native<N: Native>(mut self, native: N) -> Builder {
        self.natives
            .push(Box::new(move |builder| builder.native(native)));
        self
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
    pub fn vendors(
        self,
        vendors: std::collections::BTreeMap<String, runtime::test::Vendor>,
    ) -> Builder {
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

    /// Starts the kernel: opens `log`, `blob` with the release, and `ssh`, answers its endpoint,
    /// and applies the declaration it keeps.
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
            credential,
            endpoint,
            directories,
            release,
            proc,
            clock,
            natives,
            room,
            collect,
            #[cfg(feature = "test-utils")]
            seed,
            #[cfg(feature = "test-utils")]
            vendors,
            #[cfg(feature = "test-utils")]
            stderr,
        } = self;
        let keys = ssh::Keys::from(credential.seed());
        let state = directories.state.clone();
        let builder = runtime::Kernel::host(credential, wire::Wire(endpoint), directories)
            .proc(proc.clone())
            .clock(clock.clone());
        let handle = builder.kernel();
        let log = log::native::Component::new(handle.clone(), state.join(native::LOG), now);
        let room = room.unwrap_or_else(|| blob::Room::Disk(state.join(native::BLOB)));
        let blob = blob::Component::open(handle, log.log(), room, clock, collect)
            .await
            .map_err(Error::Blob)?;
        if let Some(release) = &release {
            blob.release(release).await.map_err(Error::Release)?;
        }
        let ssh = ssh::Server::new(state.join(native::SSH), &keys, proc).map_err(Error::Ssh)?;
        let mut builder = builder
            .handler(log.clone())
            .native(blob.clone())
            .store(blob.clone())
            .handler(ssh);
        for make in natives {
            builder = make(builder);
        }
        #[cfg(feature = "test-utils")]
        {
            if let Some(seed) = seed {
                builder = builder.seed(seed);
            }
            if let Some(vendors) = vendors {
                builder = builder.vendors(vendors);
            }
            if stderr {
                builder = builder.stderr();
            }
        }
        let runtime = builder.start().map_err(Error::State)?;
        Ok(Kernel {
            runtime,
            log,
            #[cfg(feature = "test-utils")]
            blob,
        })
    }
}

/// Returns the milliseconds since the Unix epoch.
fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}
