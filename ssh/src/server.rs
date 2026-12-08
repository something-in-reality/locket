//! [`Server`]: the protocol of the native component `ssh`, one `sshd -i` per stream.

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use kernel::proc::Command;
use kernel::{Proc, Protocol, Stream};
use locket::Principal;
use tokio::io::AsyncWriteExt as _;
use tracing::{debug, warn};

use crate::error::Result;
use crate::keys::Keys;
use crate::{OPENSSH, program, write};

/// The host key's file in the server's directory.
const HOST_KEY: &str = "ssh_host_ed25519_key";

/// The file of the user key sshd authorizes, in the server's directory.
const AUTHORIZED_KEYS: &str = "authorized_keys";

/// sshd's configuration file in the server's directory.
const CONFIG: &str = "sshd_config";

/// The protocol of the native component `ssh`: one `sshd -i` per stream, run through the
/// kernel's [`Proc`].
///
/// [`Server::new`] writes the host key, the authorized user key and `sshd_config` into one
/// directory; sshd reads nothing under `/etc/ssh` and authenticates by the user key alone.
///
/// Run as root, as on NixOS, sshd logs in root and the host's users, each session a login shell
/// through PAM; the host's system declares the `sshd` PAM service with a logind session. Run as a
/// user, as on a Mac, it logs in that user alone, without PAM. The kernel admits a stream before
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
///     .serve(locket::ssh::NAME, locket::ssh::PACKAGE, locket::ssh::ALPN, server)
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

    /// Runs `sshd -i` on `stream`, which `principal` opened, until sshd exits and its output is
    /// written.
    async fn run(self, principal: Principal, stream: Stream) {
        let mut sshd = match self.proc.spawn(self.sshd()) {
            Ok(sshd) => sshd,
            Err(error) => {
                warn!(%principal, %error, "sshd failed to start");
                return;
            }
        };
        let Stream {
            mut send,
            mut recv,
        } = stream;
        let mut stdin = sshd.stdin;
        let upstream = async move {
            if let Err(error) = tokio::io::copy(&mut recv, &mut stdin).await {
                debug!(%error, "client stream ended");
            }
        };
        let downstream = async {
            tokio::io::copy(&mut sshd.stdout, &mut send).await?;
            send.shutdown().await
        };
        let ((), sent) = tokio::join!(upstream, downstream);
        match sshd.status.await {
            Ok(status) => debug!(%principal, status, "sshd exited"),
            Err(error) => debug!(%principal, %error, "sshd's status failed to read"),
        }
        if let Err(error) = sent {
            warn!(%principal, %error, "failed to relay sshd output");
        }
    }
}

impl Protocol for Server {
    fn serve(
        &self,
        principal: Principal,
        stream: Stream,
    ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(self.clone().run(principal, stream))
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
mod tests {
    use identity::{Root, Seed};
    use kernel::test::{Output, Programs};
    use tokio::io::AsyncReadExt as _;

    use super::*;

    // The configuration names the server's own files, root, publickey alone, and the client's
    // `COLORTERM`.
    #[test]
    fn config_names_its_files() {
        let config = sshd_config(Path::new("/var/lib/locket/ssh"), true);
        for expected in [
            "HostKey \"/var/lib/locket/ssh/ssh_host_ed25519_key\"\n",
            "AuthorizedKeysFile \"/var/lib/locket/ssh/authorized_keys\"\n",
            "AuthenticationMethods publickey\n",
            "PermitRootLogin prohibit-password\n",
            "Subsystem sftp internal-sftp\n",
            "AcceptEnv COLORTERM\n",
            "UsePAM yes\n",
        ] {
            assert!(config.contains(expected), "{expected}: {config}");
        }
        assert!(!config.contains(" /etc/ssh"), "{config}");
    }

    // Run as a user, as on a Mac, sshd admits no root, without PAM, and quotes paths that hold a
    // space.
    #[test]
    fn config_of_a_user_admits_no_root() {
        let directory = Path::new("/Users/dyl/Library/Application Support/locket/dev/ssh");
        let config = sshd_config(directory, false);
        for expected in [
            "HostKey \"/Users/dyl/Library/Application Support/locket/dev/ssh/ssh_host_ed25519_key\"\n",
            "PermitRootLogin no\n",
            "AuthenticationMethods publickey\n",
        ] {
            assert!(config.contains(expected), "{expected}: {config}");
        }
        assert!(!config.contains("UsePAM"), "{config}");
    }

    fn keys() -> Keys {
        let seed = Seed::<Root>::generate()
            .child(&"dev".parse().expect("a name"))
            .child(&"dev-3".parse().expect("a name"));
        Keys::from(&seed)
    }

    // The server writes the host key for root alone, and the authorized key and the
    // configuration for every user to read.
    #[test]
    fn new_writes_the_files_sshd_reads() {
        let keys = keys();
        let state = tempfile::tempdir().expect("a directory");
        let directory = state.path().join("ssh");
        Server::new(&directory, &keys, Programs::default()).expect("a server");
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
        Server::new(&directory, &keys, Programs::default()).expect("the same files again");
    }

    // A server runs locket's sshd by its path in inetd mode on the directory's `sshd_config`.
    #[test]
    fn sshd_reads_the_directorys_config() {
        let state = tempfile::tempdir().expect("a directory");
        let directory = state.path().join("ssh");
        let server = Server::new(&directory, &keys(), Programs::default()).expect("a server");
        let sshd = server.sshd();
        assert_eq!(Path::new(&sshd.program), program("sshd"));
        let config = directory.join(CONFIG).display().to_string();
        assert_eq!(sshd.arguments, ["-i", "-e", "-f", config.as_str()]);
    }

    // A stream is the standard input and output of one `sshd -i` on the directory's
    // `sshd_config`.
    #[tokio::test]
    async fn a_stream_is_sshds_standard_streams() {
        let state = tempfile::tempdir().expect("a directory");
        let directory = state.path().join("ssh");
        let programs = Programs::default();
        programs.insert(&program("sshd").display().to_string(), |command: Command, input: Vec<u8>| async move {
            let mut stdout = command.arguments.join(" ").into_bytes();
            stdout.extend(input);
            Output {
                stdout,
                ..Output::default()
            }
        });
        let server = Server::new(&directory, &keys(), programs).expect("a server");
        let (client, served) = Stream::pair(1 << 10);
        let serving = tokio::spawn(server.serve(Principal::Anonymous, served));
        let Stream { mut send, mut recv } = client;
        send.write_all(b" hello").await.expect("the stream is written");
        drop(send);
        let mut read = String::new();
        recv.read_to_string(&mut read).await.expect("the stream is read");
        serving.await.expect("the server ends");
        let config = directory.join(CONFIG);
        assert_eq!(read, format!("-i -e -f {} hello", config.display()));
    }
}
