//! The configuration, and the processes of Nix and Git.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    env::{self, consts},
    fs,
    io::Seek,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{self, Stdio},
    sync::Mutex,
};

use anyhow::{Context, Result, ensure};
use futures::{StreamExt as _, TryStreamExt as _, stream};
use locket_core::HostName;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use tempfile::{TempDir, tempdir, tempdir_in, tempfile};
use tokio::{
    fs::File,
    io::{AsyncReadExt as _, empty},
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
    pub(crate) derivation: PathBuf,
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
    pub(crate) derivation: PathBuf,
}

/// A provider as Nix describes it.
#[derive(Deserialize)]
pub(crate) struct Provider {
    pub(crate) component: PathBuf,
    /// What builds the component.
    pub(crate) derivation: PathBuf,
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

/// The machine with the store in which a system is built: a host, or this one.
pub(crate) type Builder<'a> = Option<&'a HostName>;

/// The programs of Nix, which reach the hosts, as builders and as sources, as `locket run` does.
///
/// What has been evaluated or built is not deleted from its store until this value is dropped, or, at
/// another builder, until `release`.
pub(crate) struct Nix {
    ssh: Ssh,
    /// The links to what is in the store of this machine, which its garbage collector follows.
    links: TempDir,
    /// The sessions that have such links at other builders, each until its input ends.
    sessions: Mutex<Vec<Child>>,
}

impl Nix {
    pub(crate) fn new() -> Result<Self> {
        Ok(Self { ssh: Ssh::new()?, links: tempdir()?, sessions: Mutex::default() })
    }

    /// Returns the platform of this machine.
    pub(crate) fn platform() -> String {
        format!("{}-{}", consts::ARCH, consts::OS.replace("macos", "darwin"))
    }

    /// Evaluates the configuration in this directory.
    pub(crate) async fn configuration(&self) -> Result<Configuration> {
        self.describe("locket").await
    }

    /// Evaluates a description: `locket`, `secrets`, `hosts.<name>`, `apps`, or `providers`.
    pub(crate) async fn describe<T: DeserializeOwned>(&self, name: &str) -> Result<T> {
        ensure!(Path::new("flake.nix").exists(), "there is no `flake.nix` in this directory");
        let description = format!(".#legacyPackages.{}.descriptions.{name}", Self::platform());
        let file = self.realise(None, &[description]).await?;
        Ok(serde_json::from_slice(&fs::read(file)?)?)
    }

    // r[deploy.program]
    /// Replaces this program by the one that the flake names, unless it is that one. The arguments are
    /// the same.
    pub(crate) async fn start_named() -> Result<Self> {
        let nix = Self::new()?;
        let package = format!(".#packages.{}.default", Self::platform());
        let evaluate = ["eval", "--raw", &format!("{package}.outPath")];
        let path = output(nix.command("nix", None).args(evaluate), empty()).await?;
        let named = Path::new(&path).join("bin/locket");
        let running = fs::canonicalize(env::current_exe()?).ok();
        if running.is_some() && running == fs::canonicalize(&named).ok() {
            return Ok(nix);
        }
        let built = nix.realise(None, &[package]).await;
        built.context("the `locket` that the flake names can't be built")?;
        // The new program does not know the directories of this value.
        drop(nix);
        let error = process::Command::new(&named).args(env::args_os().skip(1)).exec();
        Err(error).with_context(|| format!("`{}`", named.display()))
    }

    /// Replaces the revisions of the inputs of the flake, or that of one of them.
    pub(crate) async fn update(&self, input: Option<String>) -> Result<()> {
        run(self.command("nix", None).args(["flake", "update"]).args(input)).await
    }

    /// Builds derivations of the store of this machine in the store of `builder`.
    pub(crate) async fn build(&self, builder: Builder<'_>, paths: &[&PathBuf]) -> Result<()> {
        // Without arguments, `nix build` builds the default package of the flake.
        if paths.is_empty() {
            return Ok(());
        }
        if let Some(host) = builder {
            let mut outputs = Command::new("nix-store");
            outputs.args(["--query", "--outputs"]).args(paths);
            let outputs = output(&mut outputs, empty()).await?.replace('\n', " ");
            // The collector also follows a link to a path that does not exist yet. The links end with
            // the session, whose input ends with this process.
            let session = format!(
                "d=$(mktemp -d /nix/var/nix/gcroots/locket.XXXXXX) && ln -s {outputs} $d && echo && cat
                 rm -r $d"
            );
            let mut ssh = Command::new("ssh");
            ssh.arg("-F").arg(self.ssh.config()).args([&format!("root@{host}"), &session]);
            ssh.stdin(Stdio::piped()).stdout(Stdio::piped());
            let mut session = ssh.spawn()?;
            let linked = session.stdout.as_mut().context("the output is a pipe")?.read_u8().await;
            linked.with_context(|| format!("`{host}`"))?;
            self.sessions.lock().expect("no panic").push(session);
        }
        let outputs: Vec<_> = paths.iter().map(|path| format!("{}^out", path.display())).collect();
        self.realise(builder, &outputs).await.map(drop)
    }

    /// Ends the sessions with other builders, when what they have built is no longer needed there.
    pub(crate) fn release(&self) {
        self.sessions.lock().expect("no panic").clear();
    }

    /// Evaluates and builds what `names` name, and returns the link to the first one.
    async fn realise(&self, builder: Builder<'_>, names: &[String]) -> Result<PathBuf> {
        let link = tempdir_in(&self.links)?.keep().join("link");
        let mut build = self.command("nix", builder);
        // Only one process at a time can write the cache of a flake's evaluations.
        build.args(["build", "--no-eval-cache", "--no-warn-dirty", "--log-format", "raw"]);
        run(build.args(["--eval-store", "auto", "--out-link"]).arg(&link).args(names)).await?;
        Ok(link)
    }

    /// Returns the paths of a system that no public cache contains, each after those that it
    /// references, and the paths of the cache that these reference.
    pub(crate) async fn closure(
        &self,
        builder: Builder<'_>,
        system: &Path,
    ) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
        let list = async |mut command: Command, paths: &[PathBuf]| {
            let paths = output(command.args(paths), empty()).await?;
            anyhow::Ok(paths.lines().map(PathBuf::from).collect::<Vec<_>>())
        };
        let query = |option| {
            let mut query = self.command("nix-store", builder);
            query.args(["--query", option]);
            query
        };
        let all = list(query("--requisites"), &[system.to_owned()]).await?;
        let absent = async |paths| {
            let mut check = Command::new("nix-store");
            check.args([
                "--store",
                "https://cache.nixos.org",
                "--check-validity",
                "--print-invalid",
            ]);
            list(check, paths).await
        };
        let absent = stream::iter(all.chunks(32)).map(absent).buffer_unordered(16);
        let absent: HashSet<_> = absent.try_concat().await?.into_iter().collect();
        let (archives, cached): (Vec<_>, Vec<_>) =
            all.into_iter().partition(|path| absent.contains(path));
        if archives.is_empty() {
            return Ok((archives, vec![system.to_owned()]));
        }
        let needed: HashSet<_> =
            list(query("--references"), &archives).await?.into_iter().collect();
        Ok((archives, cached.into_iter().filter(|path| needed.contains(path)).collect()))
    }

    /// Returns the targets of those of the links `names` that a store path has.
    pub(crate) async fn links(
        &self,
        builder: Builder<'_>,
        path: &Path,
        names: &[&str],
    ) -> Result<Vec<PathBuf>> {
        let mut list = self.command("nix", builder);
        let list = list.args(["store", "ls", "--json", "--recursive"]).arg(path);
        let list = serde_json::from_str::<Value>(&output(list, empty()).await?)?;
        let targets = names.iter().filter_map(|name| list["entries"][name]["target"].as_str());
        Ok(targets.map(PathBuf::from).collect())
    }

    /// Writes the archive of a store path to a file that has no name, and returns the file.
    pub(crate) async fn export(&self, builder: Builder<'_>, path: &Path) -> Result<File> {
        let mut file = tempfile()?;
        let mut export = self.command("nix-store", builder);
        run(export.arg("--export").arg(path).stdout(file.try_clone()?)).await?;
        file.rewind()?;
        Ok(File::from_std(file))
    }

    /// Returns a command that uses the store of `builder`.
    fn command(&self, program: &str, builder: Builder<'_>) -> Command {
        let (ssh, mut command) =
            (format!("-F '{}'", self.ssh.config().display()), Command::new(program));
        command.env("GIT_SSH_COMMAND", format!("ssh {ssh}")).env("NIX_SSHOPTS", ssh);
        if let Some(host) = builder {
            // The `PATH` of a login does not contain it on macOS.
            let daemon = "remote-program=/run/current-system/sw/bin/nix-daemon";
            command.env("NIX_REMOTE", format!("ssh-ng://root@{host}?{daemon}"));
        }
        command
    }
}

/// Runs a command, which prints its progress and its errors. Dropping the future ends it.
async fn run(command: &mut Command) -> Result<()> {
    let status = command.kill_on_drop(true).status().await.context("`nix`")?;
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
