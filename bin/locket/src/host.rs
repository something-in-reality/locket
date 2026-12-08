//! A host's kernel: the native components every host runs ([`natives`]), the machine the command
//! runs on ([`Machine`]), and the kernel the command starts there.
//!
//! A host runs its kernel as a service (`locket kernel`) or in the command, never both. Either is
//! the same kernel: `kernel` and `proc`, which are the kernel's own, beside `log`, `blob` and
//! `ssh`. The command's adds `locket`, the native component its requests are sent as, and the
//! release it is installed with.

use std::fmt;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use futures::future::BoxFuture;
use identity::{Credential, Host};
use kernel::proc::{Command, Process};
use kernel::{Builder, Directories, Kernel, Message, Native, Proc};
use locket::declaration::Declaration;
use locket::{Error, Principal, native};

/// The machine the command runs on: what its host's kernel is made of.
pub struct Machine {
    /// The directories of its kernel: a path a `filesystem` grant names is under `root`.
    pub directories: Directories,
    /// Its programs, which `proc` and `ssh` run.
    pub proc: Arc<dyn Proc>,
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

/// Returns `builder` with the native components every host runs beside the kernel's own:
/// `log`, its store under `directories`; `blob`; and `ssh`, whose sshd `proc` runs with the
/// host's `keys`. Returns `log` beside it, through which a native component of the host reads
/// and appends.
///
/// # Errors
///
/// Returns the error of `ssh`'s files that do not write.
pub fn natives(
    builder: Builder,
    host: &str,
    keys: &ssh::Keys,
    directories: &Directories,
    proc: Arc<dyn Proc>,
) -> Result<(Builder, log::native::Component), ssh::Error> {
    let log = log::native::Component::new(host, directories.state.join(native::LOG), now);
    let blob = blob::Component::new(host, log.log());
    let ssh = ssh::Server::new(
        directories.state.join(native::SSH),
        keys,
        Programs(proc.clone()),
    )?;
    let builder = builder
        .proc(Programs(proc))
        .native(log.clone())
        .native(blob)
        .native(ssh);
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
    fn name(&self) -> &str {
        native::LOCKET
    }

    fn handle(&self, _: Principal, _: Message) -> BoxFuture<'static, locket::Result<Message>> {
        Box::pin(async { Err(Error::Reject("`locket` exports nothing".into())) })
    }

    fn apply(&self, _: Arc<Declaration>) {}
}

/// The kernel the command runs on its machine, and its `log`.
pub(crate) struct Started {
    /// The kernel.
    pub(crate) kernel: Kernel,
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
    let host = credential.names().host.as_str().to_owned();
    let keys = ssh::Keys::from(credential.seed());
    let Machine {
        directories,
        proc,
        kernel,
    } = machine;
    let builder = kernel(credential, directories.clone())
        .await
        .context("failed to make the kernel")?;
    let (builder, log) = natives(builder, &host, &keys, &directories, proc)
        .context("failed to write `ssh`'s files")?;
    let kernel = builder
        .native(Own)
        .release(release)
        .start()
        .await
        .context("failed to start the kernel")?;
    Ok(Started {
        kernel,
        log: log.log(),
    })
}
