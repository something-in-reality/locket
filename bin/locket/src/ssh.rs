//! `locket ssh [USER@][LOCKET/]HOST [-- <COMMAND>...]`: an SSH session to a host's sshd, a
//! NixOS host's or a Mac's, whose sshd logs in its primary user alone.
//!
//! `locket ssh` finds the locket that declares the host ([`Settings::locket_of`]) when it runs
//! among a locket's files, else this machine's membership. The host's keys derive from the key
//! by the locket's name and the host's, so the session reaches nothing but the target: its sshd
//! presents the derived host key and authorizes the derived user key ([`ssh::Session`]). The
//! session runs over iroh, on an endpoint bound on the relay the locket's identity pins, or from
//! a Mac to its own guest over the hypervisor's channel ([`session`]). It is the one way into a
//! host: no client configuration or key file is written.
//!
//! Among a locket's files `locket ssh` refuses a host the locket does not declare, and root on a
//! Mac. From a machine's membership the connection answers both: a name that is no host's fails
//! to connect, and a Mac's sshd refuses root.

use std::io::Cursor;
use std::path::Path;
use std::process::{ExitCode, Stdio};
use std::str::FromStr;

use anyhow::{Context as _, Result, bail};
use declaration::Class;
use identity::{Host, Name, Seed};
use iroh::Endpoint;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite};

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
pub(crate) async fn run(
    settings: &Settings,
    target: Target,
    command: &[String],
) -> Result<ExitCode> {
    let source = match settings::nearest(&settings.start(Path::new("."))?) {
        Some(top) => {
            let (name, file) = settings.locket_of(&top, &target.host)?;
            Source::Files { top, name, file }
        }
        None => settings.source(target.host.locket.as_ref())?,
    };
    let root = settings::root()?;
    let host = &target.host.host;
    let membership = match source {
        Source::Files { file, .. } => {
            let declaration = settings::open(&file, &root)?;
            permitted(&target, declaration.host(host)?.class())?;
            declaration.membership()
        }
        Source::Membership(membership) => membership,
    };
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
async fn guest(
    name: &Name,
) -> Option<impl AsyncRead + AsyncWrite + Unpin + Send + 'static + use<>> {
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

/// Refuses root as the target's user on a host of `class` other than NixOS: a Mac's sshd logs in
/// its primary user alone.
fn permitted(target: &Target, class: Class) -> Result<()> {
    if class != Class::Nixos && target.user.as_deref() == Some("root") {
        bail!("user `root` not permitted on host `{}`", target.host.host);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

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

    // Root is the target's user on a NixOS host alone; a Mac's sshd logs in its primary user.
    #[test]
    fn root_is_permitted_on_a_nixos_host_alone() {
        let target = |line: &str| line.parse::<Target>().expect("a target");
        permitted(&target("root@dev-3"), Class::Nixos).expect("root on a NixOS host");
        permitted(&target("laptop"), Class::Darwin).expect("the primary user on a Mac");
        permitted(&target("dyl@laptop"), Class::Darwin).expect("a user on a Mac");
        let refused = permitted(&target("root@laptop"), Class::Darwin).expect_err("root on a Mac");
        expect!["user `root` not permitted on host `laptop`"].assert_eq(&refused.to_string());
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
        assert!(
            hypervisor(&dir.path().join("absent"), &file)
                .await
                .is_none()
        );

        stream.write_all(b" and host").await.expect("a write");
        let mut read = [0; 14];
        stream.read_exact(&mut read).await.expect("the output");
        assert_eq!(&read, b"guest and host");
    }
}
