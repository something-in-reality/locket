//! `locket ssh [USER@][LOCKET/]HOST [-- <COMMAND>...]`: OpenSSH's `ssh` to a host, a NixOS host
//! or a Mac, whose sshd logs in its primary user alone; and `locket proxy`, the `ProxyCommand`
//! its connection runs through.
//!
//! `locket ssh` finds the locket that declares the host ([`Settings::locket_of`]) when it runs
//! among a locket's files, else this machine's membership, and writes the client's
//! configuration to `~/.ssh/locket/<locket>/` for the target, for the NixOS hosts the locket
//! declares when it runs among its files, and for each host the configuration holds already.
//! Each host's keys derive from the key by the locket's name and the host's, so `locket ssh`
//! reaches nothing but the target. It then replaces itself with the `ssh` of locket's closure
//! reading the configuration alone (`-F`). Each `ssh` opens a connection of its own through
//! `proxy`, whose errors reach the terminal. Plain `ssh` reads the same configuration through
//! `Include %d/.ssh/locket/*/config` in the system's ssh configuration, which every host's system
//! states (`programs.ssh.extraConfig`). `proxy` reads the locket's name and
//! pinned identity alone: the host's id derives from the key by the locket's name and the
//! host's, and the endpoint binds on the relay the identity pins.
//!
//! Among a locket's files `locket ssh` refuses a host the locket does not declare, and root on a
//! Mac. From a machine's membership the connection answers both: a name that is no host's fails
//! to connect, and a Mac's sshd refuses root.

use std::collections::BTreeSet;
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::str::FromStr;

use anyhow::{Context as _, Result, bail};
use declaration::Class;
use identity::{Host, Name, Root, Seed};
use iroh::Endpoint;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite};
use tokio::net::UnixStream;

use crate::reach::{self, Reach};
use crate::settings::{self, HostRef, Settings, Source};

/// The host and the user `locket ssh` names: `[USER@][LOCKET/]HOST`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    /// The user, when named; ssh's own default, the local user, otherwise.
    pub(crate) user: Option<String>,
    /// The host, and its locket when named.
    pub(crate) host: HostRef,
}

impl FromStr for Target {
    type Err = anyhow::Error;

    /// Parses `[USER@][LOCKET/]HOST`.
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

/// Opens an SSH session to the target as its user, or this process's user, and runs `command`
/// there with this process's standard streams, or the user's login shell when it is empty, as
/// [`ssh::Session::attach`] runs it. Returns the command's exit code.
///
/// It also writes the client's configuration of OpenSSH's `ssh` for the target, and for the
/// NixOS hosts its locket declares when it runs among the locket's files.
pub(crate) async fn run(settings: &Settings, target: Target, command: &[String]) -> Result<ExitCode> {
    let source = match settings::nearest(&settings.start(Path::new("."))?) {
        Some(top) => {
            let (name, file) = settings.locket_of(&top, &target.host)?;
            Source::Files { top, name, file }
        }
        None => settings.source(target.host.locket.as_ref())?,
    };
    let root = settings::root()?;
    let key = settings::key()?;
    let host = &target.host.host;
    let (membership, hosts, top) = match source {
        Source::Files { top, file, .. } => {
            let declaration = settings::open(&file, &root)?;
            declaration.host(host)?;
            let nixos = declaration
                .hosts()
                .filter(|host| host.class() == Class::Nixos)
                .map(|host| host.name().clone())
                .collect();
            let hosts = reached(&target, nixos)?;
            (declaration.membership(), hosts, Some(top))
        }
        Source::Membership(membership) => {
            let hosts = BTreeSet::from([host.clone()]);
            (membership, hosts, None)
        }
    };
    client(&root, &key, membership.name(), hosts, top.as_deref())?;
    let user = match target.user {
        Some(user) => user,
        None => local_user()?,
    };
    let seed = root.child(membership.name()).child(host);
    let reach = Reach::new(&membership, &root, [], reach::endpoint(&membership)).await?;
    let exit = reach
        .close_after(async {
            let session = session(reach.endpoint(), &seed, host, &user).await?;
            let exit = session.attach(command).await;
            // The command has ended: a connection that fails to close carries nothing more.
            let _ = session.close().await;
            match exit {
                Err(ssh::Error::Output(error)) => Err(crate::output(error)),
                exit => exit.with_context(|| format!("failed to run the session on host `{host}`")),
            }
        })
        .await?;
    Ok(ExitCode::from(exit.code()))
}

/// Opens an SSH session as `user` to host `name`, whose seed is `seed`: to a guest of this Mac
/// through its hypervisor when the guest answers there ([`guest`]), and otherwise over iroh
/// through `endpoint`.
///
/// # Errors
///
/// The host failing to answer, its key differing from the derived one, and the user being
/// refused.
pub(crate) async fn session(
    endpoint: &Endpoint,
    seed: &Seed<Host>,
    name: &Name,
    user: &str,
) -> Result<ssh::Session> {
    let keys = ssh::Keys::from(seed);
    let connected = match guest(name).await {
        Some(stream) => ssh::Session::connect(stream, &keys, user).await,
        None => match ssh::open(endpoint, seed.id().into()).await {
            Ok(stream) => ssh::Session::connect(stream, &keys, user).await,
            Err(error) => Err(error),
        },
    };
    connected.with_context(|| format!("failed to connect to host `{name}` as `{user}`"))
}

/// Returns the name of this process's user, whom a target without a user names.
fn local_user() -> Result<String> {
    let name = uzers::get_current_username().context("this process's user not found")?;
    name.into_string()
        .map_err(|name| anyhow::anyhow!("invalid user name `{}`: not UTF-8", name.display()))
}

/// The hypervisor's program below the home of the user it runs its guests as, where the Mac's
/// system installs it.
const HYPERVISOR: &str = "Applications/Hypervisor.app/Contents/MacOS/hypervisor";

/// Returns a stream to the sshd of this Mac's guest `name` through its hypervisor, where this
/// machine is a Mac holding the guest's configuration and the guest answers there; otherwise
/// `None`, and the guest is reached over iroh.
async fn guest(name: &Name) -> Option<impl AsyncRead + AsyncWrite + Unpin + Send + 'static + use<>> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let file = Path::new(build::GUESTS).join(format!("{name}.toml"));
    let home = std::env::home_dir()?;
    if !file.exists() {
        return None;
    }
    hypervisor(&home.join(HYPERVISOR), &file).await
}

/// Returns a stream to the sshd of the guest whose configuration is `file`, which `hypervisor
/// connect` joins over the hypervisor's own channel to the guest, or `None` when it ends or
/// fails before its first byte, as for a guest without the hypervisor's module.
async fn hypervisor(
    hypervisor: &Path,
    file: &Path,
) -> Option<impl AsyncRead + AsyncWrite + Unpin + Send + 'static + use<>> {
    // A hypervisor that fails to start or to answer leaves the guest to iroh.
    let mut child = tokio::process::Command::new(hypervisor)
        .arg("connect")
        .arg(file)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let input = child.stdin.take().expect("standard input is piped");
    let mut output = child.stdout.take().expect("standard output is piped");
    let mut first = [0; 1];
    match output.read(&mut first).await {
        Ok(1) => Some(tokio::io::join(Cursor::new(first).chain(output), input)),
        _ => None,
    }
}

/// Writes the client's configuration of the locket `name` under `root`, the key at `key`, to
/// `~/.ssh/locket/<name>/` for `hosts`, each reached through `locket proxy` with the locket's
/// directory `top` when it was found among its files, and returns the client.
///
/// # Errors
///
/// The home, this locket or the key failing to be found, and the configuration failing to
/// write.
pub(crate) fn client(
    root: &Seed<Root>,
    key: &Path,
    name: &Name,
    hosts: impl IntoIterator<Item = Name>,
    top: Option<&Path>,
) -> Result<ssh::Client> {
    let locket = root.child(name);
    let keys = |host: &Name| ssh::Keys::from(&locket.child(host));
    let directory = directory(name)?;
    let proxy = proxy_command(top, key, name)?;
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
    let host = &target.host.host;
    if !nixos.contains(host) && target.user.as_deref() == Some("root") {
        bail!("user `root` not permitted on host `{host}`");
    }
    nixos.insert(host.clone());
    Ok(nixos)
}

/// Joins this process's standard streams to a connection to `host`'s sshd: the `ProxyCommand` of
/// the configuration [`run`] writes. Reads the key at `key` and the name and pinned identity of
/// locket `locket`, and derives the host's id. Returns once either side has ended its stream, as
/// the host does when its sshd exits, and closes the endpoint.
pub(crate) async fn proxy(
    settings: &Settings,
    key: &Path,
    locket: &Name,
    host: &Name,
) -> Result<()> {
    let reach = Reach::at(&settings::read(key)?, &settings.source(Some(locket))?).await?;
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

/// Returns the directory of the locket `name`'s client configuration: `~/.ssh/locket/<name>`.
fn directory(name: &Name) -> Result<PathBuf> {
    let home = std::env::home_dir().context("home directory not found")?;
    Ok(home.join(".ssh").join("locket").join(name.as_str()))
}

/// Returns the `ProxyCommand` of the locket `name`: this `locket`, with the locket's directory
/// `top` by absolute path when `locket ssh` found the locket there, running `proxy` with the key
/// `key` by absolute path for the locket and the host ssh names as `%n`. Without a directory,
/// `proxy` finds the locket by this machine's membership. On a Mac, a guest of the Mac is
/// reached through its hypervisor first ([`direct`]).
fn proxy_command(top: Option<&Path>, key: &Path, name: &Name) -> Result<String> {
    let proxy = proxy_words(top, key, name)?;
    if !cfg!(target_os = "macos") {
        return Ok(proxy);
    }
    let home = std::env::home_dir().context("home directory not found")?;
    direct(&home.join(HYPERVISOR), &proxy)
}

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

/// Returns `locket proxy --key <key> <name> %n` as [`proxy_command`] states it.
fn proxy_words(top: Option<&Path>, key: &Path, name: &Name) -> Result<String> {
    let program = std::env::current_exe().context("failed to find the path of this locket")?;
    let key = fs_err::canonicalize(key)?;
    let mut words = vec![text(&program)?.to_owned()];
    if let Some(top) = top {
        let top = fs_err::canonicalize(top)?;
        words.extend(["-C".to_owned(), text(&top)?.to_owned()]);
    }
    words.extend([
        "proxy".to_owned(),
        "--key".to_owned(),
        text(&key)?.to_owned(),
        name.to_string(),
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
        assert_eq!(
            (target.user, target.host.to_string()),
            (None, "dev-3".into())
        );
        let target: Target = "dyl@work/dev-3".parse().expect("a target");
        assert_eq!(
            (target.user.as_deref(), target.host.to_string()),
            (Some("dyl"), "work/dev-3".into())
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

    // The proxy names this locket, the key by absolute path, the locket and ssh's `%n`; with
    // the directory `locket ssh` found the locket in, that directory by absolute path; without
    // one, nothing more, and proxy finds the locket by the machine's membership.
    #[test]
    fn proxy_command_carries_the_settings() {
        let dir = tempfile::tempdir().expect("a directory");
        let key = dir.path().join("key");
        std::fs::write(&key, "").expect("a key file");
        let name: Name = "dev".parse().expect("a name");
        let top = fs_err::canonicalize(dir.path()).expect("the directory");
        let top = top.to_str().expect("UTF-8");
        let key_path = fs_err::canonicalize(&key).expect("the key");
        let key_path = key_path.to_str().expect("UTF-8");
        let words = |directory: Option<&Path>| {
            let command = proxy_words(directory, &key, &name).expect("a command");
            shlex::split(&command).expect("shell words")
        };
        assert_eq!(
            words(Some(dir.path()))[1..],
            ["-C", top, "proxy", "--key", key_path, "dev", "%n"]
        );
        assert_eq!(words(None)[1..], ["proxy", "--key", key_path, "dev", "%n"]);
    }

    // A guest is reached through its hypervisor when `connect` answers, its first byte kept;
    // one that ends or fails to start before its first byte leaves the guest to iroh.
    #[tokio::test]
    async fn a_guest_answers_through_its_hypervisor_or_not_at_all() {
        use std::os::unix::fs::PermissionsExt as _;
        use tokio::io::AsyncWriteExt as _;

        let dir = tempfile::tempdir().expect("a directory");
        let program = |name: &str, script: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).expect("a script");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                .expect("an executable");
            path
        };
        let file = dir.path().join("dev-3.toml");
        let script = format!(
            "test \"$1 $2\" = \"connect {}\" || exit 1; printf guest; cat",
            file.display()
        );
        let answering = program("answering", &script);
        let mut stream = hypervisor(&answering, &file)
            .await
            .expect("an answering guest");
        let silent = program("silent", "exit 1");
        assert!(hypervisor(&silent, &file).await.is_none());
        assert!(hypervisor(&dir.path().join("absent"), &file).await.is_none());

        stream.write_all(b" and host").await.expect("a write");
        let mut read = [0; 14];
        stream.read_exact(&mut read).await.expect("the output");
        assert_eq!(&read, b"guest and host");
    }

    // On a Mac the command is one shell script: the hypervisor's `connect` for a guest whose
    // configuration this machine holds, and otherwise, or when that fails, the proxy.
    #[test]
    fn a_guest_of_this_mac_is_reached_through_its_hypervisor_first() {
        let command = direct(
            Path::new("/Users/dyl/My Apps/hypervisor"),
            "locket proxy %n",
        )
        .expect("a command");
        let words = shlex::split(&command).expect("shell words");
        assert_eq!(words[..2], ["/bin/sh", "-c"]);
        assert_eq!(
            words[2],
            "[ -e /var/lib/locket/guests/%n.toml ] && '/Users/dyl/My Apps/hypervisor' connect \
             /var/lib/locket/guests/%n.toml || exec locket proxy %n"
        );
    }
}
