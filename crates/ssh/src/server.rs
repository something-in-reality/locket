//! [`Server`]: ssh's protocol handler, one `sshd -i` per connection.

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{self, Stdio};
use std::sync::Arc;

use identity::UserName;
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use tracing::{debug, info, warn};

use crate::error::Result;
use crate::keys::Keys;
use crate::{OPENSSH, program, write};

/// The host key's file in the server's directory.
const HOST_KEY: &str = "ssh_host_ed25519_key";

/// The file of the user key sshd authorizes, in the server's directory.
const AUTHORIZED_KEYS: &str = "authorized_keys";

/// sshd's configuration file in the server's directory.
const CONFIG: &str = "sshd_config";

/// ssh's service: for each connection, `sshd -i` with its standard input and output joined to the
/// connection's first stream, and its log on the process's standard error.
///
/// [`Server::new`] writes what sshd reads into one directory: the host key, the authorized user
/// key, and `sshd_config`, which names both and nothing under `/etc/ssh`. sshd authenticates the
/// client by the user key alone. Run as root, as a NixOS host's process runs, it logs in root and
/// the host's users, each session the user's login shell through PAM, whose `sshd` service the
/// host's system declares with a logind session. Run as a user, as a Mac's process runs, it logs
/// in that user alone and without PAM, as OpenSSH serves a user without privileges. A connection
/// reaches the handler once the endpoint's hook admits its endpoint. `Server::from(directory)`
/// writes nothing and reads the files written there before; its [`Server::sshd`] is the command
/// a process runs to serve one connection on its own standard streams.
///
/// # Examples
///
/// The host process serving ssh on its router:
///
/// ```no_run
/// use identity::{Host, Seed, UserName};
/// use iroh::Endpoint;
/// use iroh::protocol::Router;
///
/// # fn serve(endpoint: Endpoint, seed: &Seed<Host>) -> ssh::Result<Router> {
/// let users = ["dyl".parse::<UserName>().expect("a user")];
/// let server = ssh::Server::new("/var/lib/belmont/ssh", &ssh::Keys::from(seed), &users)?;
/// Ok(Router::builder(endpoint).accept(ssh::ALPN, server).spawn())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Server {
    config: Arc<Path>,
}

impl Server {
    /// Writes the host key, the authorized user key and `sshd_config` into `directory`, created
    /// with mode 0755, and returns the server whose sshd reads them. sshd admits `users`, and root
    /// when this process runs as root.
    ///
    /// # Errors
    ///
    /// [`Error::Io`](crate::Error::Io) when a file fails to write.
    pub fn new(directory: impl Into<PathBuf>, keys: &Keys, users: &[UserName]) -> Result<Server> {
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
            sshd_config(&directory, users, root).as_bytes(),
            0o644,
        )?;
        Ok(Server::from(directory))
    }

    /// Returns the `sshd -i` of belmont's closure reading this server's `sshd_config`: one
    /// connection on its standard input and output, its log on its standard error.
    pub fn sshd(&self) -> process::Command {
        let mut command = process::Command::new(program("sshd"));
        command.arg("-i").arg("-e").arg("-f").arg(&*self.config);
        command
    }
}

impl From<PathBuf> for Server {
    /// Returns the server whose files [`Server::new`] wrote into `directory`, writing nothing.
    fn from(directory: PathBuf) -> Server {
        Server {
            config: Arc::from(directory.join(CONFIG)),
        }
    }
}

impl ProtocolHandler for Server {
    /// Runs `sshd -i` on the connection's first stream: the stream's bytes to its standard input,
    /// whose end it reads when the stream ends, and its standard output to the stream, which ends
    /// when sshd exits. The handler then holds the connection until the client closes it, so the
    /// client reads every byte sshd wrote. A connection that closes before it opens a stream ends
    /// unanswered.
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let remote = connection.remote_id();
        let Ok((mut send, mut recv)) = connection.accept_bi().await else {
            debug!(%remote, "a connection closed before it opened a stream");
            return Ok(());
        };
        let mut command = Command::from(self.sshd());
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        let mut sshd = command.spawn().map_err(AcceptError::from_err)?;
        info!(%remote, "ssh");
        let mut stdin = sshd.stdin.take().expect("stdin is piped");
        let mut stdout = sshd.stdout.take().expect("stdout is piped");
        let upstream = async move {
            if let Err(error) = tokio::io::copy(&mut recv, &mut stdin).await {
                debug!(%remote, %error, "the stream from the client ended");
            }
        };
        let downstream = async {
            tokio::io::copy(&mut stdout, &mut send).await?;
            send.shutdown().await
        };
        let ((), sent) = tokio::join!(upstream, downstream);
        let status = sshd.wait().await.map_err(AcceptError::from_err)?;
        debug!(%remote, %status, "sshd exited");
        match sent {
            Ok(()) => {
                connection.closed().await;
            }
            Err(error) => warn!(%remote, %error, "failed to relay sshd output"),
        }
        Ok(())
    }
}

/// Returns the `sshd_config` of a server whose files are in `directory`, admitting `users` by the
/// authorized user key alone, and accepting the client's `COLORTERM`. With `root`, the sshd of a
/// process run as root, it admits root as well and opens each session through PAM. Each path is
/// quoted, as sshd reads an argument that holds a space.
fn sshd_config(directory: &Path, users: &[UserName], root: bool) -> String {
    let allowed = root
        .then_some("root")
        .into_iter()
        .chain(users.iter().map(UserName::as_str));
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
        Some(format!(
            "AllowUsers {}",
            allowed.collect::<Vec<_>>().join(" ")
        )),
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
mod tests {
    use identity::{Root, Seed};

    use super::*;

    // The configuration names the server's own files, the users and root, publickey alone, and
    // the client's `COLORTERM`.
    #[test]
    fn config_names_its_files_and_users() {
        let users = ["dyl".parse::<UserName>().expect("a user")];
        let config = sshd_config(Path::new("/var/lib/belmont/ssh"), &users, true);
        for expected in [
            "HostKey \"/var/lib/belmont/ssh/ssh_host_ed25519_key\"\n",
            "AuthorizedKeysFile \"/var/lib/belmont/ssh/authorized_keys\"\n",
            "AuthenticationMethods publickey\n",
            "AllowUsers root dyl\n",
            "Subsystem sftp internal-sftp\n",
            "AcceptEnv COLORTERM\n",
            "UsePAM yes\n",
        ] {
            assert!(config.contains(expected), "{expected}: {config}");
        }
        assert!(!config.contains(" /etc/ssh"), "{config}");
    }

    // The sshd of a process run as a user, as a Mac's is, admits that user alone, refuses root,
    // names no PAM option, and quotes its paths, which hold a space on a Mac.
    #[test]
    fn config_of_a_user_admits_that_user_alone() {
        let users = ["dyl".parse::<UserName>().expect("a user")];
        let directory = Path::new("/Users/dyl/Library/Application Support/belmont/dev/ssh");
        let config = sshd_config(directory, &users, false);
        for expected in [
            "HostKey \"/Users/dyl/Library/Application Support/belmont/dev/ssh/ssh_host_ed25519_key\"\n",
            "AllowUsers dyl\n",
            "PermitRootLogin no\n",
            "AuthenticationMethods publickey\n",
        ] {
            assert!(config.contains(expected), "{expected}: {config}");
        }
        assert!(!config.contains("UsePAM"), "{config}");
        assert!(!config.contains("root "), "{config}");
    }

    // The server writes the host key for root alone, and the authorized key and the
    // configuration for every user to read.
    #[test]
    fn new_writes_the_files_sshd_reads() {
        let seed = Seed::<Root>::generate()
            .child(&"dev".parse().expect("a name"))
            .child(&"dev-3".parse().expect("a name"));
        let keys = Keys::from(&seed);
        let state = tempfile::tempdir().expect("a directory");
        let directory = state.path().join("ssh");
        Server::new(&directory, &keys, &[]).expect("a server");
        let mode = |name: &str| {
            let metadata = std::fs::metadata(directory.join(name)).expect("a file");
            metadata.permissions().mode() & 0o777
        };
        assert_eq!(
            (mode(HOST_KEY), mode(AUTHORIZED_KEYS), mode(CONFIG)),
            (0o600, 0o644, 0o644)
        );
        let authorized = std::fs::read_to_string(directory.join(AUTHORIZED_KEYS)).expect("a file");
        assert_eq!(
            authorized,
            format!("{}\n", keys.user_public().expect("a line"))
        );
        Server::new(&directory, &keys, &[]).expect("the same files again");
    }

    // A server of a directory runs the sshd of belmont's closure in inetd mode, its log on its
    // standard error, on the directory's `sshd_config`.
    #[test]
    fn sshd_reads_the_directorys_config() {
        let server = Server::from(PathBuf::from("/var/lib/belmont/ssh"));
        let sshd = server.sshd();
        assert_eq!(Path::new(sshd.get_program()), program("sshd"));
        let arguments: Vec<_> = sshd.get_args().collect();
        assert_eq!(
            arguments,
            ["-i", "-e", "-f", "/var/lib/belmont/ssh/sshd_config"]
        );
    }
}
