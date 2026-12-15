//! [`Server`]: the native component `shell`, which runs one `sshd -i` per session.

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::error::Result;
use crate::keys::ServerKeys;
use crate::{OPENSSH, write};

/// The name of the host key file in the server's directory.
const HOST_KEY: &str = "ssh_host_ed25519_key";

/// The name of the file in the server's directory that contains the user key sshd authorizes.
const AUTHORIZED_KEYS: &str = "authorized_keys";

/// The name of sshd's configuration file in the server's directory.
const CONFIG: &str = "sshd_config";

/// The files of the native component `shell`, which serves each session with one `sshd -i`
/// ([`sshd`] with [`Server::arguments`]) whose standard input is the request's stream and whose
/// standard output is the response's stream.
///
/// [`Server::new`] writes the host key, the authorized user key and `sshd_config` into one
/// directory. sshd reads nothing under `/etc/ssh` and authenticates only by the user key.
///
/// When run as root, as on NixOS, sshd logs in root and the host's users, with each session a
/// login shell opened through PAM; the host's system declares the `sshd` PAM service with a logind
/// session. When run as a user, as on a Mac, it logs in only that user, without PAM. The kernel
/// admits a session before the session reaches the server.
///
/// # Examples
///
/// Creating a host's server and the command for one session:
///
/// ```no_run
/// use identity::{Credential, Host};
///
/// # fn serve(credential: Credential<Host>) -> Result<(), Box<dyn std::error::Error>> {
/// let keys = shell::ServerKeys::new(credential.seed(), credential.locket());
/// let server = shell::Server::new("/var/lib/locket/shell", &keys)?;
/// let session = std::process::Command::new(shell::sshd())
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
    /// sshd admits each user by the user key, and also admits root if this process runs as root.
    ///
    /// # Errors
    ///
    /// [`Error::Files`](crate::Error::Files).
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

    /// Returns the arguments for an `sshd -i` that serves one connection on its standard streams
    /// with this server's configuration and logs to standard error. The program is [`sshd`].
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
/// The configuration admits each user only by the authorized user key and accepts `COLORTERM`.
/// If `root` is true, it also admits root and opens each session through PAM. Paths are quoted
/// because they may contain spaces.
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
