//! [`Client`], OpenSSH's client configuration for a cluster, and [`proxy`], its `ProxyCommand`.

use std::collections::BTreeSet;
use std::fs::{DirBuilder, Permissions};
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Command;

use identity::{EndpointId, Name};
use iroh::Endpoint;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};

use crate::error::{Error, Result};
use crate::keys::Keys;
use crate::{program, write};

/// The configuration file in a client's directory, and in each host's.
const CONFIG: &str = "config";

/// The subdirectory holding one directory per host, by name.
const HOSTS: &str = "hosts";

/// The known hosts file in a host's directory.
const KNOWN_HOSTS: &str = "known_hosts";

/// The user key's file in a host's directory.
const KEY: &str = "key";

/// `ServerAliveInterval` in seconds: nothing else closes a connection to a guest that was reset.
const ALIVE: u32 = 15;

/// OpenSSH's client configuration for one cluster's hosts, in a directory of its own:
///
/// - `config` includes each host's `config`;
/// - `hosts/<host>/config` is the host's `Host` block;
/// - `hosts/<host>/known_hosts` holds its host key under its name;
/// - `hosts/<host>/key` is the user key it authorizes.
///
/// A host's block reaches the host through the `ProxyCommand` by its name, `%n`, and accepts that
/// host's key alone. Plain `ssh` reads the configuration through `Include <directory>/config` in
/// `~/.ssh/config`; [`Client::ssh`] runs belmont's `ssh` with it alone.
///
/// A host's files are a function of its name, keys and `ProxyCommand`, each written atomically,
/// so concurrent writers leave each host's files as one of them wrote them.
///
/// # Examples
///
/// ```no_run
/// use identity::{Name, Root, Seed};
///
/// # fn run(root: &Seed<Root>) -> ssh::Result<()> {
/// let cluster = root.child(&"dev".parse().expect("a name"));
/// let name: Name = "dev-3".parse().expect("a name");
/// let keys = |host: &Name| ssh::Keys::from(&cluster.child(host));
/// let proxy = "belmont -C /home/dyl/infrastructure --seed /home/dyl/root.seed --cluster dev proxy %n";
/// let client = ssh::Client::write("/home/dyl/.ssh/belmont/dev", proxy, [name], keys)?;
/// let status = client.ssh("dyl@dev-3", &["uname".to_owned(), "-a".to_owned()])?.status()?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Client {
    config: PathBuf,
}

impl Client {
    /// Writes the configuration of `hosts`, and of each host `directory` already holds, and
    /// returns the client that reads it.
    ///
    /// `keys` returns a host's keys by name. `proxy` is the `ProxyCommand`, run by the user's
    /// shell, with `%n` for the host's name. The directory and keys are the user's alone.
    ///
    /// # Errors
    ///
    /// [`Error::Write`](crate::Error::Write) and [`Error::Key`](crate::Error::Key).
    pub fn write(
        directory: impl Into<PathBuf>,
        proxy: &str,
        hosts: impl IntoIterator<Item = Name>,
        keys: impl Fn(&Name) -> Keys,
    ) -> Result<Client> {
        let directory = directory.into();
        let held = directory.join(HOSTS);
        let private = |path: &Path| DirBuilder::new().recursive(true).mode(0o700).create(path);
        private(&held)?;
        fs_err::set_permissions(&directory, Permissions::from_mode(0o700))?;
        let mut hosts: BTreeSet<Name> = hosts.into_iter().collect();
        for entry in fs_err::read_dir(&held)? {
            hosts.extend(entry?.file_name().to_string_lossy().parse::<Name>());
        }
        for name in &hosts {
            let host = held.join(name.as_str());
            let keys = keys(name);
            private(&host)?;
            write(&host.join(KEY), keys.user_private()?.as_bytes(), 0o600)?;
            let known_hosts = format!("{name} {}\n", keys.host_public()?);
            write(&host.join(KNOWN_HOSTS), known_hosts.as_bytes(), 0o600)?;
            let config = host_config(&directory, proxy, name);
            write(&host.join(CONFIG), config.as_bytes(), 0o600)?;
        }
        let config = directory.join(CONFIG);
        let include = format!("Include {}\n", quoted(&held.join("*").join(CONFIG)));
        write(&config, include.as_bytes(), 0o600)?;
        Ok(Client { config })
    }

    /// Returns the `ssh` command that runs `argv` on `destination`, `<host>` or `<user>@<host>`,
    /// with this configuration alone.
    ///
    /// Each word is quoted, so the remote shell runs `argv` as given. An empty `argv` opens the
    /// user's login shell, in a terminal when standard input is one.
    ///
    /// # Errors
    ///
    /// [`Error::Quote`](crate::Error::Quote) if a word of `argv` holds a NUL byte.
    pub fn ssh(&self, destination: &str, argv: &[String]) -> Result<Command> {
        let mut command = Command::new(program("ssh"));
        // `--` ends ssh's options, so the destination and the command are read as given.
        command
            .arg("-F")
            .arg(&self.config)
            .arg("--")
            .arg(destination);
        if !argv.is_empty() {
            command.arg(shlex::try_join(argv.iter().map(String::as_str))?);
        }
        Ok(command)
    }
}

/// Returns `path` quoted, as ssh reads an argument that holds a space.
fn quoted(path: &Path) -> String {
    format!("\"{}\"", path.display())
}

/// Returns host `name`'s `Host` block for a client in `directory`.
fn host_config(directory: &Path, proxy: &str, name: &Name) -> String {
    let host = directory.join(HOSTS).join(name.as_str());
    [
        format!("Host {name}"),
        format!("\tProxyCommand {proxy}"),
        format!("\tIdentityFile {}", quoted(&host.join(KEY))),
        "\tIdentitiesOnly yes".to_owned(),
        format!("\tUserKnownHostsFile {}", quoted(&host.join(KNOWN_HOSTS))),
        "\tGlobalKnownHostsFile none".to_owned(),
        "\tStrictHostKeyChecking yes".to_owned(),
        "\tUpdateHostKeys no".to_owned(),
        "\tCheckHostIP no".to_owned(),
        "\tSendEnv COLORTERM".to_owned(),
        format!("\tServerAliveInterval {ALIVE}"),
    ]
    .iter()
    .map(|line| format!("{line}\n"))
    .collect()
}

/// Joins a `ProxyCommand`'s standard streams, `input` and `output`, to a stream to `host` on
/// [`ALPN`](crate::ALPN), returning once the host ends its side, as when its sshd exits.
///
/// The end of `input` ends the client's side.
///
/// # Errors
///
/// [`Error::Connect`](crate::Error::Connect) and [`Error::Relay`](crate::Error::Relay).
pub async fn proxy(
    endpoint: &Endpoint,
    host: EndpointId,
    mut input: impl AsyncRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
) -> Result<()> {
    let connection = endpoint
        .connect(host, crate::ALPN)
        .await
        .map_err(|source| Error::Connect { host, source })?;
    let relayed = async {
        let (mut send, mut recv) = connection.open_bi().await?;
        let upstream = async {
            tokio::io::copy(&mut input, &mut send).await?;
            send.shutdown().await
        };
        let downstream = async {
            tokio::io::copy(&mut recv, &mut output).await?;
            output.flush().await
        };
        tokio::pin!(downstream);
        tokio::select! {
            received = &mut downstream => received,
            sent = upstream => {
                sent?;
                downstream.await
            }
        }
    };
    relayed
        .await
        .map_err(|source| Error::Relay { host, source })?;
    connection.close(0u32.into(), b"");
    Ok(())
}

#[cfg(test)]
mod tests {
    use identity::{Root, Seed};

    use super::*;

    // A host's block names the host, its proxy and its own files, and shares no connection.
    #[test]
    fn host_config_names_the_host_its_proxy_and_its_files() {
        let config = host_config(
            Path::new("/home/dyl/.ssh/belmont/dev"),
            "belmont proxy %n",
            &"dev-3".parse().expect("a name"),
        );
        let expected = "Host dev-3\n\
             \tProxyCommand belmont proxy %n\n\
             \tIdentityFile \"/home/dyl/.ssh/belmont/dev/hosts/dev-3/key\"\n\
             \tIdentitiesOnly yes\n\
             \tUserKnownHostsFile \"/home/dyl/.ssh/belmont/dev/hosts/dev-3/known_hosts\"\n\
             \tGlobalKnownHostsFile none\n\
             \tStrictHostKeyChecking yes\n\
             \tUpdateHostKeys no\n\
             \tCheckHostIP no\n\
             \tSendEnv COLORTERM\n\
             \tServerAliveInterval 15\n";
        assert_eq!(config, expected);
    }

    // Each host's files are the user's alone and included; a held host is rewritten with the
    // newest proxy; each word of a command is quoted.
    #[test]
    fn write_holds_each_hosts_files_and_ssh_quotes_the_command() {
        let cluster = Seed::<Root>::generate().child(&"dev".parse().expect("a name"));
        let keys = |name: &Name| Keys::from(&cluster.child(name));
        let [dev, laptop]: [Name; 2] =
            ["dev-3", "laptop"].map(|name| name.parse().expect("a name"));
        let directory = tempfile::tempdir().expect("a directory");
        let read = |host: &str, file: &str| {
            let path = directory.path().join(HOSTS).join(host).join(file);
            std::fs::read_to_string(path).expect("a host's file")
        };
        Client::write(directory.path(), "belmont proxy %n", [laptop.clone()], keys)
            .expect("a client");
        let client =
            Client::write(directory.path(), "built proxy %n", [dev], keys).expect("a client");

        let include = std::fs::read_to_string(directory.path().join(CONFIG)).expect("a config");
        let hosts = directory.path().join(HOSTS);
        assert_eq!(
            include,
            format!("Include \"{}/*/config\"\n", hosts.display())
        );
        for host in ["dev-3", "laptop"] {
            let config = read(host, CONFIG);
            assert!(config.starts_with(&format!("Host {host}\n")), "{config}");
            assert!(
                config.contains("\tProxyCommand built proxy %n\n"),
                "{config}"
            );
        }
        let held = keys(&laptop);
        let line = format!("laptop {}\n", held.host_public().expect("a line"));
        assert_eq!(read("laptop", KNOWN_HOSTS), line);
        assert_eq!(read("laptop", KEY), *held.user_private().expect("a key"));
        let key = std::fs::metadata(hosts.join("laptop").join(KEY)).expect("a key");
        assert_eq!(key.permissions().mode() & 0o777, 0o600);

        let argv = ["sh".to_owned(), "-c".to_owned(), "echo $HOME".to_owned()];
        let ssh = client.ssh("dyl@laptop", &argv).expect("a command");
        let arguments: Vec<_> = ssh.get_args().collect();
        assert_eq!(arguments[2..], ["--", "dyl@laptop", "sh -c 'echo $HOME'"]);
        let nul = ["a\0b".to_owned()];
        assert!(client.ssh("laptop", &nul).is_err());
    }
}
