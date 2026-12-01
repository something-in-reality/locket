//! [`Client`]: OpenSSH's client configuration for one cluster's hosts, and the `ssh` that reads it;
//! [`proxy`]: the `ProxyCommand` that carries ssh's connection to a host over iroh.

use std::collections::BTreeSet;
use std::fs::{DirBuilder, Permissions};
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Command;

use identity::{EndpointId, Name};
use iroh::Endpoint;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};

use crate::error::Result;
use crate::keys::Keys;
use crate::{program, write};

/// The configuration file in a client's directory, and in each host's.
const CONFIG: &str = "config";

/// The directory of the hosts in a client's directory, one directory per host by its name.
const HOSTS: &str = "hosts";

/// The known hosts file in a host's directory.
const KNOWN_HOSTS: &str = "known_hosts";

/// The user key's file in a host's directory.
const KEY: &str = "key";

/// How long a connection stays open after its last session ends, as `ControlPersist` reads it.
const PERSIST: &str = "10m";

/// The seconds of silence after which the client asks the host whether it is there, as
/// `ServerAliveInterval` reads them: a connection to a guest that was reset closes by nothing
/// else.
const ALIVE: u32 = 15;

/// OpenSSH's client configuration for one cluster's hosts, in a directory of its own: `config`,
/// which includes each host's; and `hosts/<host>/`, a directory per host: `config`, the host's
/// `Host` block; `known_hosts`, its host key under its name; and `key`, the user key it
/// authorizes.
///
/// A host's block connects through the `ProxyCommand` it was written with, which reaches the host
/// by its name, `%n`, and accepts that host's key alone. The sessions of one user on one host
/// share one connection, as OpenSSH's `ControlMaster` shares it: the first session opens it, its
/// socket `<user>@<host>` in the client's directory, each later session is a channel on it, and
/// it closes ten minutes after its last session ends. Plain `ssh` reads the configuration through
/// one line of `~/.ssh/config`, `Include <directory>/config`, and [`Client::ssh`] runs the `ssh`
/// of belmont's closure with it alone.
///
/// A host's files are a function of its name, its keys and the `ProxyCommand`, each written
/// whole, so clients written at once for several hosts leave each host's files as one of them
/// wrote them.
///
/// # Examples
///
/// ```no_run
/// use identity::{Name, Root, Seed};
///
/// # fn run(root: &Seed<Root>) -> exec::Result<()> {
/// let cluster = root.child(&"dev".parse().expect("a name"));
/// let name: Name = "dev-3".parse().expect("a name");
/// let keys = |host: &Name| exec::Keys::from(&cluster.child(host));
/// let proxy = "belmont -C /home/dyl/infrastructure --seed /home/dyl/root.seed --cluster dev proxy %n";
/// let client = exec::Client::write("/home/dyl/.ssh/belmont/dev", proxy, [name], keys)?;
/// let status = client.ssh("dyl@dev-3", &["uname".to_owned(), "-a".to_owned()])?.status()?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Client {
    config: PathBuf,
}

impl Client {
    /// Writes into `directory` the configuration of `hosts` and of each host it holds already,
    /// each with the keys `keys` returns for its name, and returns the client that reads it.
    /// `proxy` is the `ProxyCommand`, run by the user's shell, with `%n` for the host's name. The
    /// directory and the keys are the user's alone.
    ///
    /// # Errors
    ///
    /// [`Error::Io`](crate::Error::Io) when a file fails to write, and
    /// [`Error::Key`](crate::Error::Key) when a key fails to encode.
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

    /// Returns the `ssh` of belmont's closure reading this configuration alone, connecting to
    /// `destination`, `<host>` or `<user>@<host>`, and running `argv` there, each word quoted so
    /// the remote shell executes the vector as given. An empty `argv` opens the user's login
    /// shell in a terminal when standard input is one.
    ///
    /// # Errors
    ///
    /// [`Error::Quote`](crate::Error::Quote) when a word of `argv` holds a NUL byte.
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

/// Returns the `config` of the host `name` of a client whose files are in `directory`: its `Host`
/// block, which sends the terminal's `COLORTERM`, asks a silent host whether it is there, and
/// shares one connection per user.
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
        "\tControlMaster auto".to_owned(),
        format!("\tControlPath {}", quoted(&directory.join("%r@%n"))),
        format!("\tControlPersist {PERSIST}"),
    ]
    .iter()
    .map(|line| format!("{line}\n"))
    .collect()
}

/// Joins `input` and `output`, a `ProxyCommand`'s standard streams, to a stream of a connection to
/// `host` on [`ALPN`](crate::ALPN), opened with `endpoint`, and returns once the host has ended
/// its side, as it does when its sshd exits. The end of `input` ends the client's side.
///
/// # Errors
///
/// [`Error::Connect`](crate::Error::Connect) and [`Error::Connection`](crate::Error::Connection)
/// when the host is unreachable or the connection fails, and [`Error::Io`](crate::Error::Io) when
/// a stream fails.
pub async fn proxy(
    endpoint: &Endpoint,
    host: EndpointId,
    mut input: impl AsyncRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
) -> Result<()> {
    let connection = endpoint.connect(host, crate::ALPN).await?;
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
        received = &mut downstream => received?,
        sent = upstream => {
            sent?;
            downstream.await?;
        }
    }
    connection.close(0u32.into(), b"");
    Ok(())
}

#[cfg(test)]
mod tests {
    use identity::{Root, Seed};

    use super::*;

    // A host's block names the host, its proxy with the host's name, the host's own files alone,
    // sends `COLORTERM`, and shares one connection per user through a socket in the client's
    // directory.
    #[test]
    fn host_config_names_the_host_its_files_and_its_socket() {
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
             \tServerAliveInterval 15\n\
             \tControlMaster auto\n\
             \tControlPath \"/home/dyl/.ssh/belmont/dev/%r@%n\"\n\
             \tControlPersist 10m\n";
        assert_eq!(config, expected);
    }

    // The client writes each host's user key, its host key under its name and its block, for the
    // user alone, includes every host's block, writes a host it holds again with the proxy of
    // the newest write, and quotes each word of a command.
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
