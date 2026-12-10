//! [`Server`]: the native component `ssh`, one `sshd -i` per session.

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::error::Result;
use crate::keys::ServerKeys;
use crate::{OPENSSH, write};

/// The host key's file in the server's directory.
const HOST_KEY: &str = "ssh_host_ed25519_key";

/// The file of the user key sshd authorizes, in the server's directory.
const AUTHORIZED_KEYS: &str = "authorized_keys";

/// sshd's configuration file in the server's directory.
const CONFIG: &str = "sshd_config";

/// The files of the native component `ssh`, which answers each session with one `sshd -i`
/// ([`sshd`] with [`Server::arguments`]), whose standard input is the request's stream and whose
/// standard output is the response's.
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
/// A host's server, and the command of one session:
///
/// ```no_run
/// use identity::{Credential, Host};
///
/// # fn serve(credential: Credential<Host>) -> Result<(), Box<dyn std::error::Error>> {
/// let keys = ssh::ServerKeys::new(credential.seed(), credential.locket());
/// let server = ssh::Server::new("/var/lib/locket/ssh", &keys)?;
/// let session = std::process::Command::new(ssh::sshd())
///     .args(server.arguments())
///     .spawn()?;
/// # Ok(())
/// # }
/// ```
///
/// [`sshd`]: crate::sshd
#[derive(Debug, Clone)]
pub struct Server {
    config: Arc<Path>,
}

impl Server {
    /// Writes the host key, the authorized user key and `sshd_config` into `directory`, mode
    /// 0755, and returns the server that reads them.
    ///
    /// sshd admits each user by the user key, and root where this process runs as root.
    ///
    /// # Errors
    ///
    /// [`Error::Write`](crate::Error::Write) and [`Error::Key`](crate::Error::Key).
    pub fn new(directory: impl Into<PathBuf>, keys: &ServerKeys) -> Result<Server> {
        let directory = directory.into();
        fs_err::create_dir_all(&directory)?;
        fs_err::set_permissions(&directory, Permissions::from_mode(0o755))?;
        write(
            &directory.join(HOST_KEY),
            keys.host_private()?.as_bytes(),
            0o600,
        )?;
        let authorized = format!("{}\n", keys.operator_public()?);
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
        })
    }

    /// Returns the arguments of the `sshd -i` that serves one connection on its standard streams
    /// with this server's configuration, logging to standard error; the program is [`sshd`].
    ///
    /// [`sshd`]: crate::sshd
    pub fn arguments(&self) -> Vec<String> {
        vec![
            "-i".to_owned(),
            "-e".to_owned(),
            "-f".to_owned(),
            self.config.display().to_string(),
        ]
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
