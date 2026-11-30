//! `belmont exec [<user>@]<host> [-- <command>]`: OpenSSH's `ssh` to a host of the cluster, a
//! NixOS host the topology names; and `belmont proxy <host>`, the `ProxyCommand` its connection
//! runs through. A darwin host is no host of the cluster and serves no exec.
//!
//! `exec` writes the client's configuration for every host of the cluster to
//! `~/.ssh/belmont/<cluster>/`, each host's keys derived from the root seed, then replaces itself
//! with the `ssh` of belmont's closure reading it. Plain `ssh` reads the same configuration
//! through `Include ~/.ssh/belmont/*/config` in `~/.ssh/config`.

use std::convert::Infallible;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context as _, Result, bail};
use identity::{Host, Id, Name};
use lock::Update;

use crate::cluster::Cluster;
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
    let declaration = settings.declaration(&root, &Update::default()).await?;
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
/// the configuration [`run`] writes.
pub(crate) async fn proxy(settings: &Settings, host: &Name) -> Result<()> {
    let cluster = Cluster::open(settings).await?;
    let id = id(&cluster.declaration, host)?;
    let proxied = exec::proxy(
        cluster.endpoint(),
        id.into(),
        tokio::io::stdin(),
        tokio::io::stdout(),
    );
    cluster
        .close_after(proxied)
        .await
        .with_context(|| format!("carrying ssh's connection to host `{host}`"))
}

/// Returns the id of `host`, a host of the cluster `declaration` declares.
///
/// # Errors
///
/// The declaration declaring no such host, or declaring it a darwin host, which serves no exec.
fn id(declaration: &lock::Declaration, host: &Name) -> Result<Id<Host>> {
    declaration.host(host)?;
    match declaration.topology().hosts().get(host) {
        Some(id) => Ok(*id),
        None => bail!(
            "host `{host}` is a darwin host, which is no host of the cluster and serves no exec"
        ),
    }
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
