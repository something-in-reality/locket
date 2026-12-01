//! `belmont exec <HOST> [-- <COMMAND>...]`: OpenSSH's `ssh` to a host, a NixOS host or a Mac,
//! whose exec logs in its primary user alone; and `belmont proxy <host>`, the `ProxyCommand` its
//! connection runs through.
//!
//! `exec` finds the cluster as each reaching verb does ([`Settings::source`]) and writes the
//! client's configuration to `~/.ssh/belmont/<cluster>/` for the NixOS hosts and the target: the
//! NixOS hosts the infrastructure directory declares, or, from this machine's membership, the
//! hosts the newest declaration of the cluster's log names; each host's keys derived from the
//! root seed. It then
//! replaces itself with the `ssh` of belmont's closure reading it. Plain `ssh` reads the same
//! configuration through `Include ~/.ssh/belmont/*/config` in `~/.ssh/config`. `proxy` reads the
//! cluster's name and pinned identity alone: the host's id derives from the root seed by the
//! cluster's name and the host's, and the endpoint binds on the relay the identity pins.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::io;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context as _, Result, bail};
use declaration::Membership;
use identity::{Name, Root, Seed};
use tokio::net::UnixStream;

use crate::cluster::Reach;
use crate::settings::{self, Settings, Source};

/// The host and the user `belmont exec` names: `HOST` or `USER@HOST`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    /// The user, when named; ssh's own default, the local user, otherwise.
    pub(crate) user: Option<String>,
    /// The host.
    pub(crate) host: Name,
}

impl FromStr for Target {
    type Err = anyhow::Error;

    /// Parses `HOST` or `USER@HOST`.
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

/// Writes the client's configuration for the NixOS hosts and the target, then replaces this
/// process with `ssh` to the target, running `command` there, or the user's login shell when it is
/// empty. Returns only the reason `ssh` failed to start.
pub(crate) async fn run(
    settings: &Settings,
    target: Target,
    command: Vec<String>,
) -> Result<Infallible> {
    let root = settings.root()?;
    let (membership, nixos, infrastructure) = match settings.source()? {
        Source::Directory {
            infrastructure,
            dir,
            ..
        } => {
            let declaration = settings::open(&dir, &root)?;
            declaration.host(&target.host)?;
            let nixos = declaration.topology().hosts().keys().cloned().collect();
            (declaration.membership(), nixos, Some(infrastructure))
        }
        Source::Membership(membership) => {
            let nixos = published(&membership, &root).await?;
            (membership, nixos, None)
        }
    };
    let name = membership.name();
    let hosts = reached(&target, nixos)?;
    let cluster = root.child(name);
    let keys = hosts
        .iter()
        .map(|host| (host, exec::Keys::from(&cluster.child(host))));
    let directory = directory(name)?;
    let proxy = proxy_command(infrastructure.as_deref(), &settings.seed()?, name)?;
    let client = exec::Client::write(&directory, &proxy, keys)
        .with_context(|| format!("writing ssh's configuration to {}", directory.display()))?;
    let destination = match &target.user {
        Some(user) => format!("{user}@{}", target.host),
        None => target.host.to_string(),
    };
    let error = client.ssh(&destination, &command)?.exec();
    Err(error).context("running ssh")
}

/// Returns the hosts the client's configuration names: `nixos`, the cluster's NixOS hosts, and
/// the target's host. A host outside `nixos` is a Mac, whose exec logs in its primary user alone.
///
/// # Errors
///
/// The target naming root on a host outside `nixos`.
fn reached(target: &Target, mut nixos: BTreeSet<Name>) -> Result<BTreeSet<Name>> {
    if !nixos.contains(&target.host) && target.user.as_deref() == Some("root") {
        bail!(
            "host `{}` is a Mac, which serves its primary user alone",
            target.host
        );
    }
    nixos.insert(target.host.clone());
    Ok(nixos)
}

/// Returns the names of the NixOS hosts the newest declaration of the log of the cluster
/// `membership` names, reached under `root`.
///
/// # Errors
///
/// The log failing to answer, and a log that holds no declaration.
async fn published(membership: &Membership, root: &Seed<Root>) -> Result<BTreeSet<Name>> {
    let reach = Reach::new(membership, root, []).await?;
    reach
        .close_after(async {
            let (log, id) = reach.log();
            let declarations = log
                .fold(protocol::Declaration::newest)
                .await
                .with_context(|| format!("log host {id}"))?;
            let newest = declarations.borrow();
            let newest = newest.as_ref().with_context(|| {
                format!(
                    "expected a declaration of cluster `{}` in its log, found none; `belmont \
                     apply` publishes one",
                    membership.name()
                )
            })?;
            Ok(newest.payload.topology().hosts().keys().cloned().collect())
        })
        .await
}

/// Joins this process's standard streams to a connection to `host`'s exec: the `ProxyCommand` of
/// the configuration [`run`] writes. Reads the root seed and
/// the cluster's name and pinned identity, and derives the host's id. Returns once either side
/// has ended its stream, as the host does when its sshd exits, and closes the endpoint.
pub(crate) async fn proxy(settings: &Settings, host: &Name) -> Result<()> {
    let reach = Reach::open(settings).await?;
    let input = threaded(io::stdin()).context("reading standard input")?;
    let id = reach.host(host);
    let proxied = reach
        .close_after(exec::proxy(
            reach.endpoint(),
            id.into(),
            input,
            tokio::io::stdout(),
        ))
        .await;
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

/// Returns the directory of the cluster `name`'s client configuration: `~/.ssh/belmont/<name>`.
fn directory(name: &Name) -> Result<PathBuf> {
    let home = std::env::home_dir().context("expected a home directory, found none")?;
    Ok(home.join(".ssh").join("belmont").join(name.as_str()))
}

/// Returns the `ProxyCommand` of the cluster `name`: this `belmont`, with the root seed `seed` by
/// absolute path, and the infrastructure directory `infrastructure` by absolute path with the
/// cluster's name when exec found the cluster there, running `proxy` for the host ssh names as
/// `%n`. Without a directory, `proxy` finds the cluster by this machine's membership.
fn proxy_command(infrastructure: Option<&Path>, seed: &Path, name: &Name) -> Result<String> {
    let program = std::env::current_exe().context("finding this belmont's own path")?;
    let seed = fs_err::canonicalize(seed)?;
    let mut words = vec![text(&program)?.to_owned()];
    if let Some(infrastructure) = infrastructure {
        let infrastructure = fs_err::canonicalize(infrastructure)?;
        words.extend(["-C".to_owned(), text(&infrastructure)?.to_owned()]);
        words.extend(["--cluster".to_owned(), name.to_string()]);
    }
    words.extend([
        "--seed".to_owned(),
        text(&seed)?.to_owned(),
        "proxy".to_owned(),
    ]);
    Ok(format!(
        "{} %n",
        shlex::try_join(words.iter().map(String::as_str))?
    ))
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

    // The configuration names the NixOS hosts and the target's host, a Mac when it is none of
    // them; root on a Mac is refused in one line.
    #[test]
    fn a_mac_is_reached_as_its_primary_user() {
        let nixos: BTreeSet<Name> = ["dev-3", "dev-5"]
            .iter()
            .map(|name| name.parse().expect("a name"))
            .collect();
        let names = |hosts: BTreeSet<Name>| -> Vec<String> {
            hosts.iter().map(ToString::to_string).collect()
        };
        for line in ["laptop", "dyl@laptop"] {
            let target: Target = line.parse().expect("a target");
            let hosts = reached(&target, nixos.clone()).expect(line);
            assert_eq!(names(hosts), ["dev-3", "dev-5", "laptop"]);
        }
        let target: Target = "root@dev-3".parse().expect("a target");
        let hosts = reached(&target, nixos.clone()).expect("root on a NixOS host");
        assert_eq!(names(hosts), ["dev-3", "dev-5"]);
        let target: Target = "root@laptop".parse().expect("a target");
        let refused = reached(&target, nixos).expect_err("root on a Mac");
        assert_eq!(
            refused.to_string(),
            "host `laptop` is a Mac, which serves its primary user alone"
        );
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

    // The proxy names this belmont, the seed by absolute path, and ssh's `%n`; with the
    // infrastructure directory exec found the cluster in, that directory by absolute path and the
    // cluster; without one, nothing more, and proxy finds the cluster by the machine's membership.
    #[test]
    fn proxy_command_carries_the_settings() {
        let dir = tempfile::tempdir().expect("a directory");
        let seed = dir.path().join("root.seed");
        std::fs::write(&seed, "").expect("a seed file");
        let name: Name = "dev".parse().expect("a name");
        let infrastructure = fs_err::canonicalize(dir.path()).expect("the directory");
        let infrastructure = infrastructure.to_str().expect("UTF-8");
        let seed_path = fs_err::canonicalize(&seed).expect("the seed");
        let seed_path = seed_path.to_str().expect("UTF-8");
        let words = |directory: Option<&Path>| {
            let command = proxy_command(directory, &seed, &name).expect("a command");
            shlex::split(&command).expect("shell words")
        };
        assert_eq!(
            words(Some(dir.path()))[1..],
            [
                "-C",
                infrastructure,
                "--cluster",
                "dev",
                "--seed",
                seed_path,
                "proxy",
                "%n",
            ]
        );
        assert_eq!(words(None)[1..], ["--seed", seed_path, "proxy", "%n"]);
    }
}
