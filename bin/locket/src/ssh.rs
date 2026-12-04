//! `locket ssh [USER@][LOCKET/]HOST [-- <COMMAND>...]`: an SSH session to a host's sshd, a
//! NixOS host's or a Mac's, whose sshd logs in its primary user alone.
//!
//! `locket ssh` finds the locket that declares the host ([`Settings::locket_of`]) when it runs
//! among a locket's files, else this machine's membership. The host's keys derive from the key
//! by the locket's name and the host's, so the session reaches nothing but the target: its sshd
//! presents the derived host key and authorizes the derived user key ([`ssh::Session`]). Among
//! the files the host's driver reaches it first, as a guest is reached over its hypervisor's
//! channel on its Mac ([`provider::Driver::reach`]); a driver that does not reach it, or does not
//! answer, leaves the locket's network, an endpoint bound on the relay the locket's identity
//! pins. No client configuration or key file is written.
//!
//! [`Sessions`] runs a driver's commands on another host of the locket over such a session.
//!
//! Among a locket's files `locket ssh` refuses a host the locket does not declare, and root on a
//! Mac. From a machine's membership the connection answers both: a name that is no host's fails
//! to connect, and a Mac's sshd refuses root.

use std::io;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use declaration::{Class, Locket, Membership};
use deploy::render::Help;
use deploy::{Linked, Reach};
use identity::{EndpointId, Host, Name, Root, Seed};
use provider::{Child, async_trait};

use crate::modules::Modules;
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
pub(crate) async fn run(settings: &Settings, target: Target, command: &[String]) -> Result<u8> {
    let root = settings::root()?;
    let source = match settings::nearest(&settings.start(Path::new("."))?) {
        Some(top) => Source::Files(settings.locket_of(&top, &target.host, &root)?.1),
        None => settings.source(target.host.locket.as_ref())?,
    };
    let name = &target.host.host;
    let user = match &target.user {
        Some(user) => user.clone(),
        None => local_user()?,
    };
    let (membership, locket) = match source.locket(&root)? {
        Some(locket) => {
            permitted(&target, locket.host(name)?.class())?;
            (locket.membership(), Some(locket))
        }
        None => (source.membership(&root)?, None),
    };
    let seed = root.child(membership.name()).child(name);
    let reach = settings::reach(&membership, &root).await?;
    reach
        .close_after(async {
            if let Some(locket) = &locket {
                let sessions = Sessions::new(&reach, &membership, &root)?;
                let modules = Modules::open(locket, &root, Arc::new(sessions))?;
                if let Some(stream) = driven(&modules.linked(), locket, name).await? {
                    return attach(stream, &seed, &user, command).await;
                }
            }
            let stream = ssh::open(reach.endpoint(), EndpointId::from(seed.id())).await;
            let stream = stream.with_context(|| format!("failed to reach host `{name}`"))?;
            attach(stream, &seed, &user, command).await
        })
        .await
}

/// Returns the stream to `name`'s sshd its driver of `linked` reaches, or `None` where it is
/// reached on the locket's network: one its driver does not reach, or reaches through what does
/// not answer.
async fn driven(
    linked: &Linked<'_>,
    locket: &Locket,
    name: &Name,
) -> Result<Option<provider::Reach>> {
    let host = locket.host(name)?;
    let kind = host
        .machine()
        .map_or("existing", |machine| machine.kind.as_str());
    let Some(driver) = linked.driver(kind) else {
        return Ok(None);
    };
    let declared = provider::Host {
        name: name.clone(),
        id: host.id(),
        system: host.system(),
        machine: host.machine().cloned(),
        requirements: provider::Requirements::default(),
        public_keys: std::collections::BTreeMap::new(),
        reported: None,
    };
    match driver.reach(&declared).await {
        Ok(stream) => Ok(Some(stream)),
        Err(provider::Error::Unreachable { .. }) => Ok(None),
        Err(error) if error.is_transient() => Ok(None),
        Err(error) => Err(anyhow::Error::from(error))
            .with_context(|| format!("failed to reach host `{name}` through its machine")),
    }
}

/// Runs `command` in an SSH session over `stream` to the sshd of the host whose seed is `seed`,
/// as `user`, and returns its exit code.
async fn attach(
    stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    seed: &Seed<Host>,
    user: &str,
    command: &[String],
) -> Result<u8> {
    let session = ssh::Session::connect(stream, &ssh::Keys::from(seed), user).await;
    let session = session.context("failed to open the session")?;
    let exit = session.attach(command).await;
    // The command has ended: a connection that fails to close carries nothing more.
    let _ = session.close().await;
    match exit {
        Ok(exit) => Ok(exit.code()),
        Err(ssh::Error::Output(error)) => Err(deploy::render::output(error)),
        Err(error) => Err(anyhow::Error::from(error).context("failed to run the session")),
    }
}

/// Commands on the locket's hosts, each over a session `locket ssh` opens as this process's
/// user: how a driver acts on another host of the locket, as the hypervisor's on a guest's Mac.
pub(crate) struct Sessions {
    endpoint: net::Endpoint,
    locket: Seed<identity::Locket>,
    user: String,
}

impl Sessions {
    /// Returns the sessions of the locket `membership` names, under the key `root`, opened from
    /// `reach`'s endpoint.
    ///
    /// # Errors
    ///
    /// This process's user's name failing to read.
    pub(crate) fn new(
        reach: &Reach,
        membership: &Membership,
        root: &Seed<Root>,
    ) -> Result<Sessions> {
        Ok(Sessions {
            endpoint: reach.endpoint().clone(),
            locket: root.child(membership.name()),
            user: local_user()?,
        })
    }
}

#[async_trait]
impl provider::Sessions for Sessions {
    /// Opens a session to `host`'s sshd and runs `argv` there, carrying its standard error to
    /// this process's; the session closes once the command exits.
    async fn spawn(&self, host: &Name, argv: &[String]) -> provider::Result<Child> {
        let seed = self.locket.child(host);
        let unanswered = |error: ssh::Error| provider::Error::Unavailable {
            what: format!("host `{host}`"),
            source: Box::new(
                Help::new(
                    format!("failed to open a session on host `{host}`"),
                    format!(
                        "if `{host}` is not yet a host of the locket, run `locket deploy` on it"
                    ),
                )
                .caused_by(error),
            ),
        };
        let stream = ssh::open(&self.endpoint, EndpointId::from(seed.id())).await;
        let stream = stream.map_err(unanswered)?;
        let session = ssh::Session::connect(stream, &ssh::Keys::from(&seed), &self.user).await;
        let session = session.map_err(|error| match error {
            ssh::Error::HostKey | ssh::Error::Refused { .. } => provider::Error::Refused {
                what: format!("host `{host}`"),
                source: Box::new(error),
            },
            error => unanswered(error),
        })?;
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let (input, output) = tokio::io::split(theirs);
        let argv = argv.to_vec();
        let ran = tokio::spawn(async move {
            let exit = session
                .exec(&argv, input, output, tokio::io::stderr())
                .await;
            // The command has ended: a connection that fails to close carries nothing more.
            let _ = session.close().await;
            exit.map(|exit| exit.code()).map_err(io::Error::other)
        });
        Ok(Child {
            stdio: Box::new(ours),
            status: Box::pin(async move { ran.await.map_err(io::Error::other)? }),
        })
    }
}

/// Returns the name of this process's user, whom a target without a user names.
fn local_user() -> Result<String> {
    let name = uzers::get_current_username().context("this process's user not found")?;
    name.into_string()
        .map_err(|name| anyhow::anyhow!("invalid user name `{}`: not UTF-8", name.display()))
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
}
