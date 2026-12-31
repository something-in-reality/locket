//! The processes of Nix and Git.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    env::consts,
    path::{Path, PathBuf},
    process::Stdio,
};

use anyhow::{Context, Result, ensure};
use futures::{StreamExt, TryStreamExt, stream};
use locket_core::{AppName, Digest, HostName};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use tokio::{
    io::empty,
    process::{Child, Command},
};

use crate::{process::output, run::Ssh};

/// The configuration, as `flake.nix` declares it.
#[derive(Deserialize)]
pub(crate) struct Configuration {
    pub(crate) log: Log,
    pub(crate) hosts: BTreeMap<HostName, Declared>,
}

#[derive(Deserialize)]
pub(crate) struct Log {
    pub(crate) hosts: Vec<HostName>,
    pub(crate) storage: String,
    /// The hosts that copy the storage.
    pub(crate) mirrors: BTreeSet<HostName>,
}

/// A host in the configuration.
#[derive(Deserialize)]
pub(crate) struct Declared {
    pub(crate) platform: String,
}

/// A host as Nix describes it.
#[derive(Deserialize)]
pub(crate) struct Host {
    pub(crate) path: PathBuf,
    /// The secrets by their path below `/run/secrets`.
    pub(crate) secrets: BTreeMap<String, Secret>,
    pub(crate) public: bool,
    /// The local ports of the services of its modules, by their addresses.
    pub(crate) addresses: BTreeMap<String, u16>,
    /// The records of its modules.
    pub(crate) records: Vec<Value>,
    /// The ids of the values `saved` that the host publishes.
    pub(crate) saves: Vec<String>,
    /// What builds the system.
    pub(crate) outputs: String,
}

/// A secret of a host.
#[derive(Deserialize)]
pub(crate) struct Secret {
    /// The user who can read it.
    pub(crate) owner: String,
    #[serde(flatten)]
    pub(crate) source: Source,
}

/// Where the value of a secret comes from.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Source {
    /// The store path of a file that `locket secret seal` has written.
    File(PathBuf),
    /// The key of the locket and this number.
    Generated(u64),
    /// The host whose credential it is, a guest of the host with the secret.
    Credential(HostName),
}

/// An app as Nix describes it. Each secret is the store path of an encrypted file.
#[derive(Deserialize)]
pub(crate) struct App {
    pub(crate) hosts: BTreeSet<HostName>,
    pub(crate) component: PathBuf,
    pub(crate) settings: BTreeMap<String, Setting>,
    pub(crate) secrets: BTreeMap<String, PathBuf>,
    /// What builds the component.
    pub(crate) outputs: String,
}

/// A provider as Nix describes it.
#[derive(Deserialize)]
pub(crate) struct Provider {
    pub(crate) component: PathBuf,
    /// What builds the component.
    pub(crate) outputs: String,
    /// The origins of its accounts by their names.
    pub(crate) accounts: BTreeMap<String, String>,
    pub(crate) makes: Makes,
    pub(crate) resources: Value,
}

/// What a deployment needs of a provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Makes {
    /// Hosts, before the log is opened.
    Machines,
    /// DNS records, before the hosts receive the configuration.
    Records,
    /// Nothing, so it runs last.
    Others,
}

/// An argument in the configuration of an app.
#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum Setting {
    Text(String),
    /// The host on which the app runs programs as root.
    Root {
        root: HostName,
    },
}

/// Decodes a file that describes a host.
const DESCRIPTION: &str = "file: builtins.fromJSON (builtins.unsafeDiscardStringContext file.text)";

/// Decodes the files that describe the apps or the providers.
const DESCRIPTIONS: &str = "builtins.mapAttrs (_: file: builtins.fromJSON (builtins.unsafeDiscardStringContext file.text))";

/// The machine with the store in which a system is built: a host, or this one.
pub(crate) type Builder = Option<HostName>;

/// The programs of Nix. They reach the hosts, as builders and as sources, as `locket run` does.
pub(crate) struct Nix {
    ssh: Ssh,
}

impl Nix {
    pub(crate) fn new() -> Result<Self> {
        Ok(Self { ssh: Ssh::new()? })
    }

    /// Returns the platform of this machine.
    pub(crate) fn platform() -> String {
        let system = if cfg!(target_os = "macos") { "darwin" } else { consts::OS };
        format!("{}-{system}", consts::ARCH)
    }

    /// Evaluates the configuration in this directory.
    pub(crate) async fn configuration(&self) -> Result<Configuration> {
        ensure!(Path::new("flake.nix").exists(), "there is no `flake.nix` in this directory");
        self.evaluate(&[".#locket"]).await
    }

    /// Evaluates the description of a host.
    pub(crate) async fn host(&self, name: &HostName) -> Result<(HostName, Host)> {
        let host = self.evaluate(&[&format!(".#hosts.{name}"), "--apply", DESCRIPTION]).await?;
        Ok((name.clone(), host))
    }

    /// Evaluates the secrets of all hosts.
    pub(crate) async fn secrets(&self) -> Result<BTreeMap<String, Secret>> {
        self.evaluate(&[".#secrets"]).await
    }

    /// Evaluates the descriptions of the apps.
    pub(crate) async fn apps(&self) -> Result<BTreeMap<AppName, App>> {
        self.evaluate(&[".#apps", "--apply", DESCRIPTIONS]).await
    }

    /// Evaluates the descriptions of the providers.
    pub(crate) async fn providers(&self) -> Result<BTreeMap<AppName, Provider>> {
        self.evaluate(&[".#providers", "--apply", DESCRIPTIONS]).await
    }

    async fn evaluate<T: DeserializeOwned>(&self, arguments: &[&str]) -> Result<T> {
        let mut nix = self.command("nix", &None);
        let json = output(nix.args(["eval", "--json"]).args(arguments), empty()).await?;
        // r[deploy.release]
        serde_json::from_str(&json)
            .context("the flake uses another release of Locket: run `nix run . -- deploy`")
    }

    /// Replaces the revisions of the inputs of the flake, or that of one of them.
    pub(crate) async fn update(&self, input: Option<&str>) -> Result<()> {
        run(self.command("nix", &None).args(["flake", "update"]).args(input)).await
    }

    /// Builds the outputs of derivations, which are in the store of this machine.
    pub(crate) async fn build(&self, builder: &Builder, outputs: &[&str]) -> Result<()> {
        let build = ["build", "--no-link", "--eval-store", "auto"];
        run(self.command("nix", builder).args(build).args(outputs)).await
    }

    /// Returns the paths of a system that no public cache contains, each after those that it
    /// references, and the paths of the cache that these reference. `known` is not in the cache.
    pub(crate) async fn closure(
        &self,
        builder: &Builder,
        system: &Path,
        known: &HashMap<PathBuf, Digest>,
    ) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
        let store = async |mut command: Command, options: &str, paths: &[PathBuf]| {
            let paths = output(command.args(options.split(' ')).args(paths), empty()).await?;
            anyhow::Ok(paths.lines().map(PathBuf::from).collect::<Vec<_>>())
        };
        let query = |options, paths| store(self.command("nix-store", builder), options, paths);
        let all = [system.to_owned()];
        let all = query("--query --requisites", &all).await?;
        let unknown = all.iter().filter(|path| !known.contains_key(*path)).cloned();
        let unknown: Vec<_> = unknown.collect();
        let check = "--store https://cache.nixos.org --check-validity --print-invalid";
        let absent = |paths| store(Command::new("nix-store"), check, paths);
        let absent = stream::iter(unknown.chunks(32)).map(absent).buffer_unordered(16);
        let absent: HashSet<_> = absent.try_concat().await?.into_iter().collect();
        let is_archived = |path: &PathBuf| known.contains_key(path) || absent.contains(path);
        let archives: Vec<_> = all.into_iter().filter(is_archived).collect();
        if archives.is_empty() {
            return Ok((archives, vec![system.to_owned()]));
        }
        let cached = query("--query --references", &archives).await?.into_iter();
        let cached: BTreeSet<_> = cached.filter(|path| !is_archived(path)).collect();
        Ok((archives, cached.into_iter().collect()))
    }

    /// Returns the targets of those of the links `names` that a store path has.
    pub(crate) async fn links(
        &self,
        builder: &Builder,
        path: &Path,
        names: &[&str],
    ) -> Result<Vec<PathBuf>> {
        let mut list = self.command("nix", builder);
        let list = list.args(["store", "ls", "--json", "--recursive"]).arg(path);
        let list = serde_json::from_str::<Value>(&output(list, empty()).await?)?;
        let targets = names.iter().filter_map(|name| list["entries"][name]["target"].as_str());
        Ok(targets.map(PathBuf::from).collect())
    }

    /// Starts a process that writes the archive of a store path.
    pub(crate) fn export(&self, builder: &Builder, path: &Path) -> Result<Child> {
        let mut export = self.command("nix-store", builder);
        Ok(export.arg("--export").arg(path).stdout(Stdio::piped()).spawn()?)
    }

    /// Returns a command that uses the store of `builder`.
    fn command(&self, program: &str, builder: &Builder) -> Command {
        let (ssh, mut command) = (self.ssh.arguments(), Command::new(program));
        command.env("GIT_SSH_COMMAND", format!("ssh {ssh}")).env("NIX_SSHOPTS", ssh);
        if let Some(host) = builder {
            // The `PATH` of a login does not contain it on macOS.
            let daemon = "remote-program=/run/current-system/sw/bin/nix-daemon";
            command.env("NIX_REMOTE", format!("ssh-ng://root@{host}?{daemon}"));
        }
        command
    }
}

/// Runs a command, which prints its progress and its errors.
async fn run(command: &mut Command) -> Result<()> {
    let status = command.status().await.context("`nix`")?;
    ensure!(status.success(), "Nix has failed");
    Ok(())
}

/// Returns the current commit, which contains all changes and succeeds the deployed commit.
// r[deploy.successor]
pub(crate) async fn commit(deployed: &str) -> Result<String> {
    let changes = git(&["status", "--porcelain", "--untracked-files=no"]).await?;
    ensure!(changes.is_empty(), "there are changes without a commit: commit them");
    let is_successor = git(&["merge-base", "--is-ancestor", deployed, "HEAD"]).await.is_ok();
    ensure!(
        is_successor || deployed.is_empty(),
        "this branch does not contain the deployed commit {deployed}: pull or merge it"
    );
    git(&["rev-parse", "HEAD"]).await
}

/// Runs a command of Git, and returns its output.
pub(crate) async fn git(arguments: &[&str]) -> Result<String> {
    output(Command::new("git").args(arguments), empty()).await
}

/// Returns the first seven characters of a commit or a digest.
pub(crate) fn short(id: &str) -> &str {
    id.get(..7).unwrap_or(id)
}
