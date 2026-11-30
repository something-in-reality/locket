//! `belmont exec [[<user>@]<host> [-- <command>]]`: a command or a session on a host, or each
//! host's sessions.

use std::env;
use std::io::{IsTerminal as _, Write as _};
use std::process::ExitCode;
use std::str::FromStr;

use anyhow::{Context as _, Result, anyhow, bail};
use exec::Client;
use futures_util::future::join_all;
use identity::Name;

use crate::cluster::{Cluster, answer};
use crate::settings::Settings;

/// The host and the user `belmont exec` names: `<host>` or `<user>@<host>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    /// The user, when named.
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

/// Runs `command` on the target, or opens a session there when it is empty, or lists each host's
/// sessions without a target. Returns the command's or the shell's exit code.
pub(crate) async fn run(
    settings: &Settings,
    target: Option<Target>,
    command: Vec<String>,
) -> Result<ExitCode> {
    let cluster = Cluster::open(settings).await?;
    cluster
        .close_after(async {
    let Some(target) = target else {
        list(&cluster, &local_user()?).await?;
        return Ok(ExitCode::SUCCESS);
    };
    let user = target.user.map_or_else(local_user, Ok)?;
    let host = &target.host;
    let id = cluster.declaration.host(host)?.id();
    let client = Client::new(cluster.endpoint().clone(), id.into());
    let status = if command.is_empty() {
        let terminal = std::io::stdin();
        if !terminal.is_terminal() {
            bail!(
                "a session needs a terminal; run a command with `belmont exec {host} -- <command>`"
            );
        }
        client.session(&user, terminal).await
    } else {
        client
            .run(
                &user,
                command,
                std::io::stdin(),
                tokio::io::stdout(),
                tokio::io::stderr(),
            )
            .await
    };
    let status = status.with_context(|| format!("exec as `{user}` on host `{host}`"))?;
    Ok(ExitCode::from(status))
        })
        .await
}

/// Prints `user`'s sessions on each host, by host: one line per session, with its state. A host
/// that fails to answer is reported on standard error.
async fn list(cluster: &Cluster, user: &str) -> Result<()> {
    let listings = cluster.declaration.hosts().map(|host| async move {
        let client = Client::new(cluster.endpoint().clone(), host.id().into());
        let name = host.name();
        let sessions = answer(format!("host `{name}`"), client.list(user))
            .await
            .and_then(|sessions| sessions.map_err(|error| anyhow!("host `{name}`: {error}")));
        (name, sessions)
    });
    let mut stdout = std::io::stdout().lock();
    for (name, sessions) in join_all(listings).await {
        match sessions {
            Ok(sessions) => {
                for session in sessions {
                    let state = if session.attached {
                        "attached"
                    } else {
                        "detached"
                    };
                    writeln!(stdout, "{name} {} {state}", session.name)?;
                }
            }
            Err(error) => eprintln!("belmont: {error:#}"),
        }
    }
    Ok(())
}

/// Returns the local user's name, which a target without a user runs as.
fn local_user() -> Result<String> {
    env::var("USER")
        .context("expected $USER to name the local user, found none; name one as <user>@<host>")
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
}
