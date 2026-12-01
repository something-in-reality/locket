//! [`Client`]: OpenSSH's client configuration for one cluster's hosts, and the `ssh` that reads it;
//! [`proxy`]: the `ProxyCommand` that carries ssh's connection to a host over iroh.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use identity::{EndpointId, Name};
use iroh::Endpoint;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};

use crate::error::Result;
use crate::keys::Keys;
use crate::{program, write};

/// The configuration file in a client's directory.
const CONFIG: &str = "config";

/// The known hosts file in a client's directory.
const KNOWN_HOSTS: &str = "known_hosts";

/// The directory of the user keys in a client's directory, one file per host by its name.
const KEYS: &str = "keys";

/// OpenSSH's client configuration for one cluster's hosts, in a directory of its own: `config`,
/// one `Host` block naming every host; `known_hosts`, each host's host key under its name; and
/// `keys/<host>`, the user key each host authorizes.
///
/// `config` connects to a host through the `ProxyCommand` it was written with, which reaches the
/// host by its name, `%n`, and accepts that host's key alone. Plain `ssh` reads it through one
/// line of `~/.ssh/config`, `Include <directory>/config`, and [`Client::ssh`] runs the `ssh` of
/// belmont's closure with it alone.
///
/// # Examples
///
/// ```no_run
/// use identity::{Root, Seed};
///
/// # fn run(root: &Seed<Root>) -> exec::Result<()> {
/// let cluster = root.child(&"dev".parse().expect("a name"));
/// let name = "dev-3".parse().expect("a name");
/// let keys = exec::Keys::from(&cluster.child(&name));
/// let proxy = "belmont -C /home/dyl/infrastructure --seed /home/dyl/root.seed --cluster dev proxy %n";
/// let client = exec::Client::write("/home/dyl/.ssh/belmont/dev", proxy, [(&name, keys)])?;
/// let status = client.ssh("dyl@dev-3", &["uname".to_owned(), "-a".to_owned()])?.status()?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Client {
    config: PathBuf,
}

impl Client {
    /// Writes the configuration of `hosts` into `directory`, each with its name and its keys, and
    /// returns the client that reads it. `proxy` is the `ProxyCommand`, run by the user's shell,
    /// with `%n` for the host's name. The directory and the keys are the user's alone.
    ///
    /// # Errors
    ///
    /// [`Error::Io`](crate::Error::Io) when a file fails to write, and
    /// [`Error::Key`](crate::Error::Key) when a key fails to encode.
    pub fn write<'a>(
        directory: impl Into<PathBuf>,
        proxy: &str,
        hosts: impl IntoIterator<Item = (&'a Name, Keys)>,
    ) -> Result<Client> {
        use std::fs::{DirBuilder, Permissions};
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};

        let directory = directory.into();
        let keys = directory.join(KEYS);
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&keys)?;
        fs_err::set_permissions(&directory, Permissions::from_mode(0o700))?;
        let mut names = Vec::new();
        let mut known_hosts = String::new();
        for (name, host) in hosts {
            write(
                &keys.join(name.as_str()),
                host.user_private()?.as_bytes(),
                0o600,
            )?;
            writeln!(known_hosts, "{name} {}", host.host_public()?)
                .expect("a String takes every write");
            names.push(name.as_str());
        }
        write(&directory.join(KNOWN_HOSTS), known_hosts.as_bytes(), 0o600)?;
        let config = directory.join(CONFIG);
        write(
            &config,
            ssh_config(&directory, proxy, &names).as_bytes(),
            0o600,
        )?;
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
        #[expect(
            clippy::disallowed_methods,
            reason = "spawns `ssh`, which this crate owns"
        )]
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

/// Returns the `config` of a client whose files are in `directory`, for the hosts `names`, sending
/// the terminal's `COLORTERM`.
fn ssh_config(directory: &Path, proxy: &str, names: &[&str]) -> String {
    let file = |name: &str| format!("\"{}\"", directory.join(name).display());
    [
        format!("Host {}", names.join(" ")),
        format!("\tProxyCommand {proxy}"),
        format!("\tIdentityFile {}", file(&format!("{KEYS}/%n"))),
        "\tIdentitiesOnly yes".to_owned(),
        format!("\tUserKnownHostsFile {}", file(KNOWN_HOSTS)),
        "\tGlobalKnownHostsFile none".to_owned(),
        "\tStrictHostKeyChecking yes".to_owned(),
        "\tUpdateHostKeys no".to_owned(),
        "\tCheckHostIP no".to_owned(),
        "\tSendEnv COLORTERM".to_owned(),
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

    // The configuration names every host, its proxy with the host's name, the client's own files
    // alone, and sends `COLORTERM`.
    #[test]
    fn config_names_its_hosts_and_files() {
        let config = ssh_config(
            Path::new("/home/dyl/.ssh/belmont/dev"),
            "belmont proxy %n",
            &["dev-3", "laptop"],
        );
        let expected = "Host dev-3 laptop\n\
             \tProxyCommand belmont proxy %n\n\
             \tIdentityFile \"/home/dyl/.ssh/belmont/dev/keys/%n\"\n\
             \tIdentitiesOnly yes\n\
             \tUserKnownHostsFile \"/home/dyl/.ssh/belmont/dev/known_hosts\"\n\
             \tGlobalKnownHostsFile none\n\
             \tStrictHostKeyChecking yes\n\
             \tUpdateHostKeys no\n\
             \tCheckHostIP no\n\
             \tSendEnv COLORTERM\n";
        assert_eq!(config, expected);
    }

    // The client writes each host's user key, and its host key under its name, for the user
    // alone, and quotes each word of a command.
    #[test]
    fn write_holds_each_hosts_keys_and_ssh_quotes_the_command() {
        let cluster = Seed::<Root>::generate().child(&"dev".parse().expect("a name"));
        let names: Vec<Name> = ["dev-3", "laptop"]
            .iter()
            .map(|name| name.parse().expect("a name"))
            .collect();
        let directory = tempfile::tempdir().expect("a directory");
        let hosts = names
            .iter()
            .map(|name| (name, Keys::from(&cluster.child(name))));
        let client = Client::write(directory.path(), "belmont proxy %n", hosts).expect("a client");

        let known_hosts =
            std::fs::read_to_string(directory.path().join(KNOWN_HOSTS)).expect("known hosts");
        let laptop = Keys::from(&cluster.child(&names[1]));
        let line = format!("laptop {}", laptop.host_public().expect("a line"));
        assert!(
            known_hosts.lines().any(|known| known == line),
            "{known_hosts}"
        );
        let key =
            std::fs::read_to_string(directory.path().join(KEYS).join("laptop")).expect("a key");
        assert_eq!(key, *laptop.user_private().expect("a key"));

        let argv = ["sh".to_owned(), "-c".to_owned(), "echo $HOME".to_owned()];
        let ssh = client.ssh("dyl@laptop", &argv).expect("a command");
        let arguments: Vec<_> = ssh.get_args().collect();
        assert_eq!(arguments[2..], ["--", "dyl@laptop", "sh -c 'echo $HOME'"]);
        let nul = ["a\0b".to_owned()];
        assert!(client.ssh("laptop", &nul).is_err());
    }
}
