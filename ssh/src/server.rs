//! [`Server`]: the native component `ssh`, one `sshd -i` per session.

use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::{StreamExt as _, TryStreamExt as _, stream};
use kernel::proc::{Command, Process};
use kernel::{Message, Native, Pipe, Proc};
use locket::declaration::Declaration;
use locket::{Principal, native};
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio_util::io::{ReaderStream, StreamReader};
use tracing::debug;

use crate::error::Result;
use crate::keys::Keys;
use crate::{OPENSSH, program, write};

/// The host key's file in the server's directory.
const HOST_KEY: &str = "ssh_host_ed25519_key";

/// The file of the user key sshd authorizes, in the server's directory.
const AUTHORIZED_KEYS: &str = "authorized_keys";

/// sshd's configuration file in the server's directory.
const CONFIG: &str = "sshd_config";

/// The native component `ssh`: it answers each [`locket::ssh::Session`] with one `sshd -i`, run
/// through a [`Proc`], whose standard input is the request's stream and whose standard output is
/// the response's.
///
/// [`Server::new`] writes the host key, the authorized user key and `sshd_config` into one
/// directory; sshd reads nothing under `/etc/ssh` and authenticates by the user key alone.
///
/// Run as root, as on NixOS, sshd logs in root and the host's users, each session a login shell
/// through PAM; the host's system declares the `sshd` PAM service with a logind session. Run as a
/// user, as on a Mac, it logs in that user alone, without PAM. The kernel admits a session before
/// it reaches the server.
///
/// # Examples
///
/// A host's kernel serving ssh:
///
/// ```no_run
/// use identity::{Credential, Host};
/// use kernel::{Directories, Kernel, wire::Iroh};
///
/// # async fn serve(credential: Credential<Host>, wire: Iroh, directories: Directories)
/// # -> Result<(), Box<dyn std::error::Error>> {
/// let keys = ssh::Keys::from(credential.seed());
/// let server = ssh::Server::new("/var/lib/locket/ssh", &keys, kernel::proc::System)?;
/// let kernel = Kernel::host(credential, wire, directories)
///     .native(server)
///     .start()
///     .await?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct Server {
    config: Arc<Path>,
    proc: Arc<dyn Proc>,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl Server {
    /// Writes the host key, the authorized user key and `sshd_config` into `directory`, mode
    /// 0755, and returns the server that reads them and runs sshd through `proc`.
    ///
    /// sshd admits each user by the user key, and root where this process runs as root.
    ///
    /// # Errors
    ///
    /// [`Error::Write`](crate::Error::Write) and [`Error::Key`](crate::Error::Key).
    pub fn new(directory: impl Into<PathBuf>, keys: &Keys, proc: impl Proc) -> Result<Server> {
        let directory = directory.into();
        fs_err::create_dir_all(&directory)?;
        fs_err::set_permissions(&directory, Permissions::from_mode(0o755))?;
        write(
            &directory.join(HOST_KEY),
            keys.host_private()?.as_bytes(),
            0o600,
        )?;
        let authorized = format!("{}\n", keys.user_public()?);
        write(
            &directory.join(AUTHORIZED_KEYS),
            authorized.as_bytes(),
            0o644,
        )?;
        let root = rustix::process::geteuid().is_root();
        write(
            &directory.join(CONFIG),
            sshd_config(&directory, root).as_bytes(),
            0o644,
        )?;
        Ok(Server {
            config: Arc::from(directory.join(CONFIG)),
            proc: Arc::new(proc),
        })
    }

    /// Returns the `sshd -i` command that serves one connection on its standard streams with this
    /// server's configuration, logging to standard error.
    pub fn sshd(&self) -> Command {
        Command {
            program: program("sshd").display().to_string(),
            arguments: vec![
                "-i".to_owned(),
                "-e".to_owned(),
                "-f".to_owned(),
                self.config.display().to_string(),
            ],
            environment: Vec::new(),
            directory: None,
        }
    }

    /// Starts `sshd -i` for `request`, which `principal` sent, and returns the response whose
    /// stream is sshd's standard output, ended with an error where sshd exits other than with
    /// status 0.
    ///
    /// # Errors
    ///
    /// [`locket::Error::Reject`] where `request` is no session with a stream, and
    /// [`locket::Error::Retry`] where sshd does not start.
    fn serve(&self, principal: Principal, request: Message) -> locket::Result<Message> {
        locket::decode::<locket::ssh::Session>(&request.bytes)?;
        let Some(input) = request.streams.into_iter().next() else {
            return Err(locket::Error::Reject("a session carries a stream".into()));
        };
        let Process {
            mut stdin,
            stdout,
            stderr,
            status,
        } = (self.proc.spawn(self.sshd()))
            .map_err(|error| locket::Error::Retry(format!("sshd failed to start: {error}")))?;
        tokio::spawn(async move {
            // An input that ends with an error closes sshd's standard input as its end does.
            let mut input = StreamReader::new(input.map_err(io::Error::other));
            if let Err(error) = tokio::io::copy(&mut input, &mut stdin).await {
                debug!(%error, "session input ended");
            }
        });
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                debug!(%principal, "sshd: {line}");
            }
        });
        let output = ReaderStream::new(stdout).map_err(|error| {
            locket::Error::Retry(format!("sshd's output failed to read: {error}"))
        });
        let end = stream::once(async move { exited(status.await).map(Err) });
        let pipe: Pipe = Box::pin(output.chain(end.filter_map(std::future::ready)));
        Ok(Message {
            bytes: locket::encode(&()),
            streams: vec![pipe],
        })
    }
}

impl Native for Server {
    fn name(&self) -> &str {
        native::SSH
    }

    fn handle(
        &self,
        principal: Principal,
        request: Message,
    ) -> BoxFuture<'static, locket::Result<Message>> {
        let server = self.clone();
        Box::pin(async move { server.serve(principal, request) })
    }

    fn apply(&self, _: Arc<Declaration>) {}
}

/// Returns the error a session's stream ends with after sshd's output, from sshd's exit status:
/// none for status 0.
fn exited(status: io::Result<i32>) -> Option<locket::Error> {
    match status {
        Ok(0) => None,
        Ok(status) => Some(locket::Error::Reject(format!(
            "sshd exited with status {status}"
        ))),
        Err(error) => Some(locket::Error::Retry(format!(
            "sshd's status failed to read: {error}"
        ))),
    }
}

/// Returns the `sshd_config` of a server in `directory`.
///
/// It admits each user by the authorized user key alone and accepts `COLORTERM`; with `root` it
/// also admits root and opens each session through PAM. Paths are quoted, as they may hold a
/// space.
fn sshd_config(directory: &Path, root: bool) -> String {
    let root_login = if root { "prohibit-password" } else { "no" };
    let quoted = |path: &Path| format!("\"{}\"", path.display());
    let lines = [
        Some(format!("HostKey {}", quoted(&directory.join(HOST_KEY)))),
        Some(format!(
            "AuthorizedKeysFile {}",
            quoted(&directory.join(AUTHORIZED_KEYS))
        )),
        Some("AuthenticationMethods publickey".to_owned()),
        Some("PasswordAuthentication no".to_owned()),
        Some("KbdInteractiveAuthentication no".to_owned()),
        Some(format!("PermitRootLogin {root_login}")),
        Some(format!("ModuliFile {OPENSSH}/etc/ssh/moduli")),
        Some("Subsystem sftp internal-sftp".to_owned()),
        Some("AcceptEnv COLORTERM".to_owned()),
        Some("PrintMotd no".to_owned()),
        Some("PrintLastLog no".to_owned()),
        root.then(|| "UsePAM yes".to_owned()),
    ];
    lines
        .into_iter()
        .flatten()
        .map(|line| format!("{line}\n"))
        .collect()
}

#[cfg(test)]
mod tests;
