//! `belmont exec [<user>@]<host> [-- <command>]`: OpenSSH's `ssh` to a host of the cluster, a
//! NixOS host the topology names; and `belmont proxy <host>`, the `ProxyCommand` its connection
//! runs through. A darwin host is no host of the cluster and serves no exec.
//!
//! `exec` opens the declaration, writes the client's configuration for every host of the cluster
//! to `~/.ssh/belmont/<cluster>/`, each host's keys derived from the root seed, then replaces
//! itself with the `ssh` of belmont's closure reading it. Plain `ssh` reads the same
//! configuration through `Include ~/.ssh/belmont/*/config` in `~/.ssh/config`. `proxy` reads
//! the cluster's `cluster.lock` alone: the host's id derives from the root seed by the cluster's
//! name and the host's, and the endpoint binds on the relay the lock pins.

use std::convert::Infallible;
use std::io;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context as _, Result, bail};
use identity::{Host, Id, Name};
use tokio::net::UnixStream;

use crate::settings::Settings;

/// The host and the user `belmont exec` names: `<host>` or `<user>@<host>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    /// The user, when named; ssh's own default, the local user, otherwise.
    pub(crate) user: Option<String>,
    /// The host.
    pub(crate) host: Name,
}

impl FromStr for Target {
    type Err = anyhow::Error;

    /// Parses `<host>` or `<user>@<host>`.
    fn from_str(text: &str) -> Result<Self> {
        let (user, host) = match text.split_once('@') {
            Some(("", _)) => bail!("expected a user before `@`, found none"),
            Some((user, host)) => (Some(user.to_owned()), host),
            None => (None, text),
        };
        Ok(Target {
            user,
            host: host.parse()?,
        })
    }
}

/// Writes the client's configuration for every host of the cluster, then replaces this process
/// with `ssh` to the target, running `command` there, or the user's login shell when it is empty.
/// Returns only the reason `ssh` failed to start.
pub(crate) async fn run(
    settings: &Settings,
    target: Target,
    command: Vec<String>,
) -> Result<Infallible> {
    let root = settings.root()?;
    let declaration = settings.declaration(&root)?;
    id(&declaration, &target.host)?;
    let name = declaration.name();
    let cluster = root.child(name);
    let hosts = declaration
        .topology()
        .hosts()
        .keys()
        .map(|host| (host, exec::Keys::from(&cluster.child(host))));
    let directory = directory(name)?;
    let client = exec::Client::write(&directory, &proxy_command(settings, name)?, hosts)
        .with_context(|| format!("writing ssh's configuration to {}", directory.display()))?;
    let destination = match &target.user {
        Some(user) => format!("{user}@{}", target.host),
        None => target.host.to_string(),
    };
    let error = client.ssh(&destination, &command)?.exec();
    Err(error).context("running ssh")
}

/// Joins this process's standard streams to a connection to `host`'s exec: the `ProxyCommand` of
/// the configuration [`run`] writes, which names the hosts of the cluster alone. Reads the root
/// seed and `cluster.lock`, which [`run`] wrote, and derives the host's id. Returns once either
/// side has ended its stream, as the host does when its sshd exits, and closes the endpoint.
pub(crate) async fn proxy(settings: &Settings, host: &Name) -> Result<()> {
    let root = settings.root()?;
    let (name, dir) = settings.cluster()?;
    let pinned = lock::Lock::read(&dir)?.with_context(|| {
        format!(
            "expected {}, found none; `belmont exec` writes it",
            dir.join(lock::LOCK).display()
        )
    })?;
    let cluster = root.child(&name);
    pinned.verify(&cluster)?;
    let client = crate::cluster::bind(&cluster, pinned.relay(), []).await?;
    let input = threaded(io::stdin()).context("reading standard input")?;
    let id = cluster.child(host).id();
    let proxied = exec::proxy(client.endpoint(), id.into(), input, tokio::io::stdout()).await;
    client.endpoint().close().await;
    proxied.with_context(|| format!("carrying ssh's connection to host `{host}`"))
}

/// Returns a stream of what `input` yields, read on a thread of its own and carried through a
/// socket pair. A blocking read is never cancelled: the thread waits on `input`, and the process
/// exits while `input` stays open. The stream ends with `input`.
fn threaded(mut input: impl io::Read + Send + 'static) -> io::Result<UnixStream> {
    let (mut writer, reader) = std::os::unix::net::UnixStream::pair()?;
    std::thread::spawn(move || io::copy(&mut input, &mut writer));
    reader.set_nonblocking(true)?;
    UnixStream::from_std(reader)
}

/// Returns the id of `host`, a host of the cluster `declaration` declares.
///
/// # Errors
///
/// The declaration declaring no such host, or declaring it a darwin host, which serves no exec.
fn id(declaration: &lock::Declaration, host: &Name) -> Result<Id<Host>> {
    declaration.host(host)?;
    declaration
        .topology()
        .hosts()
        .get(host)
        .copied()
        .with_context(|| {
            format!(
                "host `{host}` is a darwin host, which is no host of the cluster and serves no exec"
            )
        })
}

/// Returns the directory of the cluster `name`'s client configuration: `~/.ssh/belmont/<name>`.
fn directory(name: &Name) -> Result<PathBuf> {
    let home = std::env::home_dir().context("expected a home directory, found none")?;
    Ok(home.join(".ssh").join("belmont").join(name.as_str()))
}

/// Returns the `ProxyCommand` of the cluster `name`: this `belmont`, with the infra directory and
/// the root seed by absolute path, running `proxy` for the host ssh names as `%n`.
fn proxy_command(settings: &Settings, name: &Name) -> Result<String> {
    let program = std::env::current_exe().context("finding this belmont's own path")?;
    let infra = fs_err::canonicalize(&settings.infra)?;
    let seed = fs_err::canonicalize(settings.seed()?)?;
    let words = [
        text(&program)?,
        "--infra",
        text(&infra)?,
        "--seed",
        text(&seed)?,
        "--cluster",
        name.as_str(),
        "proxy",
    ];
    Ok(format!("{} %n", shlex::try_join(words)?))
}

/// Returns `path` as UTF-8, which ssh's configuration holds.
fn text(path: &Path) -> Result<&str> {
    path.to_str()
        .with_context(|| format!("expected a UTF-8 path, found {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_is_a_host_with_an_optional_user() {
        let target: Target = "dev-3".parse().expect("a target");
        assert_eq!((target.user, target.host.as_str()), (None, "dev-3"));
        let target: Target = "dyl@dev-3".parse().expect("a target");
        assert_eq!(
            (target.user.as_deref(), target.host.as_str()),
            (Some("dyl"), "dev-3")
        );
        assert!("@dev-3".parse::<Target>().is_err());
        assert!("dyl@".parse::<Target>().is_err());
        assert!("dyl@Dev 3".parse::<Target>().is_err());
    }

    // A read of the threaded input returns what was written while the input stays open, and the
    // runtime then shuts down at once; the input's end ends the stream.
    #[test]
    fn threaded_input_never_holds_the_runtime() {
        use std::io::Write as _;
        use tokio::io::AsyncReadExt as _;

        let (input, mut held) = io::pipe().expect("a pipe");
        held.write_all(b"ssh").expect("a write");
        let ran = std::thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().expect("a runtime");
            let read = runtime.block_on(async {
                let mut stream = threaded(input).expect("a stream");
                let mut read = [0; 3];
                stream.read_exact(&mut read).await.map(|_| read)
            });
            drop(runtime);
            read
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !ran.is_finished() {
            assert!(
                std::time::Instant::now() < deadline,
                "expected the read and the runtime's shutdown within 10 s"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(&ran.join().expect("the thread").expect("a read"), b"ssh");

        let (input, mut held) = io::pipe().expect("a pipe");
        held.write_all(b"end").expect("a write");
        drop(held);
        let runtime = tokio::runtime::Runtime::new().expect("a runtime");
        let read = runtime.block_on(async {
            let mut read = Vec::new();
            let mut stream = threaded(input).expect("a stream");
            stream.read_to_end(&mut read).await.map(|_| read)
        });
        assert_eq!(read.expect("the input to its end"), b"end");
    }

    // The proxy names this belmont, the settings by absolute path, the cluster, and ssh's `%n`.
    #[test]
    fn proxy_command_carries_the_settings() {
        let dir = tempfile::tempdir().expect("a directory");
        let seed = dir.path().join("root.seed");
        std::fs::write(&seed, "").expect("a seed file");
        let settings = Settings {
            infra: dir.path().to_owned(),
            seed: Some(seed.clone()),
            cluster: None,
        };
        let name: Name = "dev".parse().expect("a name");
        let command = proxy_command(&settings, &name).expect("a command");
        let words = shlex::split(&command).expect("shell words");
        let infra = fs_err::canonicalize(dir.path()).expect("the directory");
        let seed = fs_err::canonicalize(&seed).expect("the seed");
        assert_eq!(
            words[1..],
            [
                "--infra",
                infra.to_str().expect("UTF-8"),
                "--seed",
                seed.to_str().expect("UTF-8"),
                "--cluster",
                "dev",
                "proxy",
                "%n",
            ]
        );
    }
}
