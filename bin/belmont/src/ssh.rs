//! `belmont ssh <HOST> [-- <COMMAND>...]`: OpenSSH's `ssh` to a host, a NixOS host or a Mac,
//! whose sshd logs in its primary user alone; and `belmont proxy <host>`, the `ProxyCommand` its
//! connection runs through.
//!
//! `belmont ssh` finds the cluster as each reaching verb does ([`Settings::source`]) and writes
//! the client's configuration to `~/.ssh/belmont/<cluster>/` for the target, for the NixOS hosts
//! the declaration declares when it runs in one, and for each host the configuration holds
//! already. Each host's keys derive from the root seed by the cluster's name and the host's, so
//! `belmont ssh` reaches nothing but the target. It then replaces itself with the `ssh` of
//! belmont's closure reading the configuration. Each `ssh` opens a connection of its own through
//! `proxy`, whose errors reach the terminal. Plain `ssh` reads the same configuration through
//! `Include ~/.ssh/belmont/*/config` in `~/.ssh/config`. `proxy` reads the cluster's name and
//! pinned identity alone: the host's id derives from the root seed by the cluster's name and the
//! host's, and the endpoint binds on the relay the identity pins.
//!
//! In a declaration `belmont ssh` refuses a host the cluster does not declare, and root on
//! a Mac. From a machine's membership the connection answers both: a name that is no host's
//! fails to connect, and a Mac's sshd refuses root.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::io;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context as _, Result, bail};
use declaration::Class;
use identity::{Name, Root, Seed};
use tokio::net::UnixStream;

use crate::cluster::Reach;
use crate::settings::{self, Settings, Source};

/// The host and the user `belmont ssh` names: `HOST` or `USER@HOST`.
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
            Some(("", _)) => bail!("invalid target: missing user before `@`"),
            Some((user, host)) => (Some(user.to_owned()), host),
            None => (None, text),
        };
        Ok(Target {
            user,
            host: host.parse()?,
        })
    }
}

/// Writes the client's configuration for the target, and for the NixOS hosts the infrastructure
/// directory declares when the cluster is found in one, then replaces this process with `ssh` to
/// the target, running `command` there, or the user's login shell when it is empty. Returns only
/// the reason `ssh` failed to start.
pub(crate) fn run(settings: &Settings, target: Target, command: &[String]) -> Result<Infallible> {
    let source = settings.source()?;
    let root = settings.root()?;
    let (membership, hosts, infrastructure) = match source {
        Source::Directory {
            infrastructure,
            file,
            ..
        } => {
            let declaration = settings::open(&file, &root)?;
            declaration.host(&target.host)?;
            let nixos = declaration
                .hosts()
                .filter(|host| host.class() == Class::Nixos)
                .map(|host| host.name().clone())
                .collect();
            let hosts = reached(&target, nixos)?;
            (declaration.membership(), hosts, Some(infrastructure))
        }
        Source::Membership(membership) => {
            let hosts = BTreeSet::from([target.host.clone()]);
            (membership, hosts, None)
        }
    };
    let client = client(
        settings,
        &root,
        membership.name(),
        hosts,
        infrastructure.as_deref(),
    )?;
    let destination = match &target.user {
        Some(user) => format!("{user}@{}", target.host),
        None => target.host.to_string(),
    };
    let error = client.ssh(&destination, command)?.exec();
    Err(error).context("failed to run ssh")
}

/// Writes the client's configuration of the cluster `name` under `root` to
/// `~/.ssh/belmont/<name>/` for `hosts`, each reached through `belmont proxy` with the
/// declaration `infrastructure` when the cluster was found in one, and returns the client.
///
/// # Errors
///
/// The home, this belmont or the root seed failing to be found, and the configuration failing
/// to write.
pub(crate) fn client(
    settings: &Settings,
    root: &Seed<Root>,
    name: &Name,
    hosts: impl IntoIterator<Item = Name>,
    infrastructure: Option<&Path>,
) -> Result<ssh::Client> {
    let cluster = root.child(name);
    let keys = |host: &Name| ssh::Keys::from(&cluster.child(host));
    let directory = directory(name)?;
    let proxy = proxy_command(infrastructure, &settings.seed()?, name)?;
    ssh::Client::write(&directory, &proxy, hosts, keys).with_context(|| {
        format!(
            "failed to write the ssh configuration to `{}`",
            directory.display()
        )
    })
}

/// Returns the hosts the client's configuration names in a declaration: `nixos`,
/// the NixOS hosts it declares, and the target's host. A host outside `nixos` is a Mac, whose
/// sshd logs in its primary user alone.
///
/// # Errors
///
/// The target naming root on a host outside `nixos`.
fn reached(target: &Target, mut nixos: BTreeSet<Name>) -> Result<BTreeSet<Name>> {
    if !nixos.contains(&target.host) && target.user.as_deref() == Some("root") {
        bail!("user `root` not permitted on host `{}`", target.host);
    }
    nixos.insert(target.host.clone());
    Ok(nixos)
}

/// Joins this process's standard streams to a connection to `host`'s sshd: the `ProxyCommand` of
/// the configuration [`run`] writes. Reads the root seed and
/// the cluster's name and pinned identity, and derives the host's id. Returns once either side
/// has ended its stream, as the host does when its sshd exits, and closes the endpoint.
pub(crate) async fn proxy(settings: &Settings, host: &Name) -> Result<()> {
    let reach = Reach::open(settings).await?;
    let input = threaded(io::stdin()).context("failed to read standard input")?;
    let id = reach.host(host);
    let proxied = reach
        .close_after(ssh::proxy(
            reach.endpoint(),
            id.into(),
            input,
            tokio::io::stdout(),
        ))
        .await;
    proxied.with_context(|| format!("failed to carry the ssh connection to host `{host}`"))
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
    let home = std::env::home_dir().context("home directory not found")?;
    Ok(home.join(".ssh").join("belmont").join(name.as_str()))
}

/// Returns the `ProxyCommand` of the cluster `name`: this `belmont`, with the root seed `seed` by
/// absolute path, and the declaration `infrastructure` by absolute path with the
/// cluster's name when `belmont ssh` found the cluster there, running `proxy` for the host ssh names as
/// `%n`. Without a directory, `proxy` finds the cluster by this machine's membership. On a Mac,
/// a guest of the Mac is reached through its hypervisor first ([`direct`]).
fn proxy_command(infrastructure: Option<&Path>, seed: &Path, name: &Name) -> Result<String> {
    let proxy = proxy_words(infrastructure, seed, name)?;
    if !cfg!(target_os = "macos") {
        return Ok(proxy);
    }
    let home = std::env::home_dir().context("home directory not found")?;
    direct(&home.join(HYPERVISOR), &proxy)
}

/// The hypervisor's program below the home of the user it runs its guests as, where the Mac's
/// system installs it.
const HYPERVISOR: &str = "Applications/Hypervisor.app/Contents/MacOS/hypervisor";

/// Returns the `ProxyCommand` that reaches a guest of this Mac through `hypervisor`, the
/// hypervisor's program, and any other host through `proxy`: where this machine holds the
/// configuration of the guest ssh names as `%n`, `hypervisor connect` joins the connection to
/// the guest's sshd over the hypervisor's own channel, and when it fails, which it does only
/// before its first byte, as for a guest without the hypervisor's module, `proxy` carries the
/// connection.
fn direct(hypervisor: &Path, proxy: &str) -> Result<String> {
    let hypervisor = shlex::try_quote(text(hypervisor)?)?;
    let guest = format!("{}/%n.toml", build::GUESTS);
    let script = format!("[ -e {guest} ] && {hypervisor} connect {guest} || exec {proxy}");
    Ok(shlex::try_join(["/bin/sh", "-c", &script])?)
}

/// Returns `belmont proxy %n` as [`proxy_command`] states it.
fn proxy_words(infrastructure: Option<&Path>, seed: &Path, name: &Name) -> Result<String> {
    let program = std::env::current_exe().context("failed to find the path of this belmont")?;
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
        .with_context(|| format!("invalid path `{}`: not UTF-8", path.display()))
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
            "user `root` not permitted on host `laptop`"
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
    // declaration `belmont ssh` found the cluster in, that directory by absolute path and the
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
            let command = proxy_words(directory, &seed, &name).expect("a command");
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

    // On a Mac the command is one shell script: the hypervisor's `connect` for a guest whose
    // configuration this machine holds, and otherwise, or when that fails, the proxy.
    #[test]
    fn a_guest_of_this_mac_is_reached_through_its_hypervisor_first() {
        let command = direct(
            Path::new("/Users/dyl/My Apps/hypervisor"),
            "belmont proxy %n",
        )
        .expect("a command");
        let words = shlex::split(&command).expect("shell words");
        assert_eq!(words[..2], ["/bin/sh", "-c"]);
        assert_eq!(
            words[2],
            "[ -e /var/lib/belmont/guests/%n.toml ] && '/Users/dyl/My Apps/hypervisor' connect \
             /var/lib/belmont/guests/%n.toml || exec belmont proxy %n"
        );
    }
}
