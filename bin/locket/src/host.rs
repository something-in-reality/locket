//! A host's kernel: the native components every host runs ([`natives`]), the machine the command
//! runs on ([`Machine`]), and the kernel the command starts there.
//!
//! A host runs its kernel as a service (`locket kernel`) or in the command, never both. Either is
//! the same kernel: `kernel` and `proc`, which are the kernel's own, beside `log`, `blob` and
//! `ssh`. The command's adds `locket`, the native component its requests are sent as. Each holds
//! the components of the release it is installed with in its store.

use std::fmt;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use futures::future::BoxFuture;
use identity::{Credential, Host};
use kernel::proc::{Command, Process};
use kernel::{Builder, Directories, Native, Proc, Running};
use locket::native;

/// The machine the command runs on: what its host's kernel is made of.
pub struct Machine {
    /// The directories of its kernel: a path a `filesystem` grant names is under `root`.
    pub directories: Directories,
    /// Its programs, which `proc` and `ssh` run.
    pub proc: Arc<dyn Proc>,
    /// Where `blob` keeps its store.
    pub room: blob::Room,
    /// Returns the builder of its kernel, of the host whose credential it is given, with its
    /// wire and the directories given, before the command adds its components.
    #[allow(
        clippy::type_complexity,
        reason = "the one constructor of a host's kernel"
    )]
    pub kernel: Box<
        dyn FnOnce(Credential<Host>, Directories) -> BoxFuture<'static, io::Result<Builder>> + Send,
    >,
}

impl fmt::Debug for Machine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Machine")
            .field("directories", &self.directories)
            .finish_non_exhaustive()
    }
}

/// A host's programs, shared between `proc` and `ssh`.
#[derive(Clone)]
struct Programs(Arc<dyn Proc>);

impl Proc for Programs {
    fn spawn(&self, command: Command) -> io::Result<Process> {
        self.0.spawn(command)
    }
}

/// Returns `builder` with the native components every host runs beside the kernel's own: `log`,
/// its store under `directories`; `blob`, the kernel's store, in `room`, holding the components
/// of the release in `release`; and `ssh`, whose sshd `proc` runs with the host's `keys`. Returns
/// `log` beside it, through which a native component of the host reads and appends.
///
/// # Errors
///
/// Returns the error of `ssh`'s files that do not write, of `blob`'s store that does not open,
/// or of the release that does not read.
pub async fn natives(
    builder: Builder,
    keys: &ssh::Keys,
    directories: &Directories,
    room: blob::Room,
    proc: Arc<dyn Proc>,
    release: &Path,
) -> Result<(Builder, log::native::Component)> {
    let kernel = builder.kernel();
    let log = log::native::Component::new(kernel.clone(), directories.state.join(native::LOG), now);
    let clock = kernel::clock::System::new();
    let blob = blob::Component::open(kernel, log.log(), room, clock, blob::COLLECT)
        .await
        .context("failed to open `blob`'s store")?;
    blob.release(release)
        .await
        .context("failed to add the release to `blob`'s store")?;
    let ssh = ssh::Server::new(
        directories.state.join(native::SSH),
        keys,
        Programs(proc.clone()),
    )
    .context("failed to write `ssh`'s files")?;
    let builder = builder
        .proc(Programs(proc))
        .handler(log.clone())
        .native(blob.clone())
        .store(blob)
        .handler(ssh);
    Ok((builder, log))
}

/// Returns the milliseconds since the Unix epoch.
fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}

/// The native component `locket`: what the command's requests are sent as. It exports nothing.
struct Own;

impl Native for Own {
    const NAME: &'static str = native::LOCKET;
}

/// The kernel the command runs on its machine, and its `log`.
pub(crate) struct Started {
    /// The kernel.
    pub(crate) kernel: Running,
    /// Its `log`.
    pub(crate) log: log::Log,
}

/// Starts the kernel of the host `credential` is of on `machine`: with the native components
/// every host runs, `locket`, and the components of the release in `release`. It applies the
/// declaration it keeps.
///
/// # Errors
///
/// Returns the error of a kernel that does not build or start.
pub(crate) async fn start(
    machine: Machine,
    credential: Credential<Host>,
    release: &Path,
) -> Result<Started> {
    let keys = ssh::Keys::from(credential.seed());
    let Machine {
        directories,
        proc,
        room,
        kernel,
    } = machine;
    let builder = kernel(credential, directories.clone())
        .await
        .context("failed to make the kernel")?;
    let (builder, log) = natives(builder, &keys, &directories, room, proc, release).await?;
    let kernel = builder
        .native(Own)
        .start()
        .context("failed to start the kernel")?;
    Ok(Started {
        kernel,
        log: log.log(),
    })
}
