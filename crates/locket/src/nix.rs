//! The configuration, the stores of Nix, and Git.

use std::{
    collections::{BTreeMap, BTreeSet},
    env::{self, consts},
    fs,
    io::Seek,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use anyhow::{Context, Result, ensure};
use daemon::{Daemon, SOCKET};
use flake::LocalFlake;
use locket_core::HostName;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use store::{BinaryCache, Build, DerivingPath, Event, Signatures, Store, StorePath, nar};
use tokio::{fs::File, process::Command, task::spawn_blocking};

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

/// Nix, which uses the store of a machine by its Nix daemon. It reaches the hosts, as builders and as
/// sources, as `locket run` does.
///
/// What has been evaluated, built, copied or found in a store is not deleted from it until this value is
/// dropped, or [`Nix::release`] is called.
pub(crate) struct Nix {
    ssh: Ssh,
    /// The connections that no operation uses, by their machine. The daemon keeps what an operation
    /// has used while its connection is open.
    idle: Mutex<BTreeMap<Option<HostName>, Vec<Arc<Daemon>>>>,
}

impl Nix {
    pub(crate) fn new() -> Result<Self> {
        Ok(Self { ssh: Ssh::new()?, idle: Mutex::default() })
    }

    /// Closes the connections.
    pub(crate) fn release(&self) {
        self.idle().clear();
    }

    fn idle(&self) -> MutexGuard<'_, BTreeMap<Option<HostName>, Vec<Arc<Daemon>>>> {
        self.idle.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns the platform of this machine.
    pub(crate) fn platform() -> String {
        format!("{}-{}", consts::ARCH, consts::OS.replace("macos", "darwin"))
    }

    /// Evaluates the configuration in this directory.
    pub(crate) async fn configuration(&self) -> Result<Configuration> {
        self.evaluate("locket").await
    }

    /// Evaluates the descriptions `hosts.<name>` of a host, `apps`, or `providers`.
    pub(crate) async fn describe<T: DeserializeOwned>(&self, name: &str) -> Result<T> {
        self.evaluate(&format!("legacyPackages.{}.{name}", Self::platform())).await
    }

    /// Evaluates an output of the flake in this directory.
    pub(crate) async fn evaluate<T: DeserializeOwned>(&self, output: &str) -> Result<T> {
        let output = output.to_owned();
        let json = self.with_flake(move |flake| Ok(flake.json(&output)?)).await?;
        Ok(serde_json::from_str(&json)?)
    }

    // r[deploy.program]
    /// Replaces this program by the one that the flake names, unless it is that one. The arguments are
    /// the same.
    pub(crate) async fn start_named() -> Result<Self> {
        let nix = Self::new()?;
        let output = format!("packages.{}.default", Self::platform());
        let package: PathBuf = nix.evaluate(&format!("{output}.outPath")).await?;
        let named = package.join("bin/locket");
        let running = fs::canonicalize(env::current_exe()?).ok();
        if running.is_some() && running == fs::canonicalize(&named).ok() {
            return Ok(nix);
        }
        let derivation: PathBuf = nix.evaluate(&format!("{output}.drvPath")).await?;
        let built = nix.build(None, &[&derivation]).await;
        built.context("the `locket` that the flake names can't be built")?;
        // The new program does not know the directory of this value.
        drop(nix);
        let error = process::Command::new(&named).args(env::args_os().skip(1)).exec();
        Err(error).with_context(|| format!("`{}`", named.display()))
    }

    /// Replaces the revisions of the inputs of the flake, or that of one of them.
    pub(crate) async fn update(&self, input: Option<String>) -> Result<()> {
        self.with_flake(move |flake| Ok(flake.update(input.as_deref())?)).await
    }

    async fn with_flake<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&LocalFlake) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        ensure!(Path::new("flake.nix").exists(), "there is no `flake.nix` in this directory");
        let ssh = Some(format!("ssh -F '{}'", self.ssh.config().display()));
        self.with_store(None, move |store| {
            operation(&LocalFlake { ssh, log: Box::new(print), ..LocalFlake::new(store.clone()) })
        })
        .await
    }

    /// Builds derivations of the store of this machine in the store of `builder`.
    pub(crate) async fn build(&self, builder: Builder<'_>, paths: &[&PathBuf]) -> Result<()> {
        let derivations = paths.iter().map(|path| store_path(path)).collect::<Result<_>>()?;
        self.with_store(builder, move |store| {
            let from = Daemon::connect(SOCKET, "/", Box::new(print))?;
            store::copy(&from, &**store, &derivations, Signatures::Ignored, &print)?;
            let output = |derivation| DerivingPath::Output { derivation, output: "out".into() };
            Ok(store.realise(&derivations.into_iter().map(output).collect())?)
        })
        .await
    }

    /// Returns the paths of a system that no public cache contains, each after those that it
    /// references, and the paths of the cache that these reference.
    pub(crate) async fn closure(
        &self,
        builder: Builder<'_>,
        system: &Path,
    ) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
        let system = store_path(system)?;
        self.with_store(builder, move |store| {
            let mut archives = store.closure(&[system.clone()].into())?;
            let cache = BinaryCache::new("https://cache.nixos.org", Vec::new());
            let cached = cache.valid(&archives.iter().map(|info| info.path.clone()).collect())?;
            archives.retain(|info| !cached.contains(&info.path));
            let is_needed = |path: &&StorePath| {
                **path == system || archives.iter().any(|info| info.references.contains(*path))
            };
            let cached = cached.iter().filter(is_needed).map(|path| path.to_string().into());
            let absent = archives.iter().map(|info| info.path.to_string().into());
            Ok((absent.collect(), cached.collect()))
        })
        .await
    }

    /// Returns the targets of those of the links `names` that a store path has.
    pub(crate) async fn links(
        &self,
        builder: Builder<'_>,
        path: &Path,
        names: &'static [&str],
    ) -> Result<Vec<PathBuf>> {
        let path = store_path(path)?;
        self.with_store(builder, move |store| {
            let (mut archive, directory) = (Vec::new(), tempfile::tempdir()?);
            store.archive(&path, &mut archive)?;
            let copy = directory.path().join("copy");
            nar::restore(&*archive, &copy)?;
            Ok(names.iter().filter_map(|name| fs::read_link(copy.join(name)).ok()).collect())
        })
        .await
    }

    /// Writes the archive of a store path to a file that has no name, and returns the file.
    pub(crate) async fn export(&self, builder: Builder<'_>, path: &Path) -> Result<File> {
        let path = store_path(path)?;
        self.with_store(builder, move |store| {
            let mut file = tempfile::tempfile()?;
            store::export(&**store, &[path].into(), &mut file)?;
            file.rewind()?;
            Ok(File::from_std(file))
        })
        .await
    }

    /// Calls `operation` with a connection to the store of `builder`, and keeps the connection if it
    /// succeeds.
    async fn with_store<T: Send + 'static>(
        &self,
        builder: Builder<'_>,
        operation: impl FnOnce(&Arc<Daemon>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let idle = self.idle().get_mut(&builder.cloned()).and_then(Vec::pop);
        let ssh = builder.map(|host| {
            let mut ssh = process::Command::new("ssh");
            ssh.arg("-F").arg(self.ssh.config()).arg(format!("root@{host}"));
            // The `PATH` of a login does not contain it on macOS.
            ssh.args(["/run/current-system/sw/bin/nix-daemon", "--stdio"]);
            ssh
        });
        let used = spawn_blocking(move || {
            let store = match (idle, ssh) {
                (Some(store), _) => store,
                (None, None) => Arc::new(Daemon::connect(SOCKET, "/", Box::new(print))?),
                (None, Some(ssh)) => Arc::new(Daemon::spawn(ssh, Box::new(print))?),
            };
            let result = operation(&store)?;
            anyhow::Ok((store, result))
        });
        let (store, result) = match builder {
            None => used.await??,
            Some(host) => used.await?.with_context(|| format!("`{host}`"))?,
        };
        self.idle().entry(builder.cloned()).or_default().push(store);
        Ok(result)
    }
}

/// Calls `operation` with the store of this machine.
pub(crate) async fn with_store<T: Send + 'static>(
    log: impl Fn(Event<'_>) + Send + Sync + 'static,
    operation: impl FnOnce(Daemon) -> Result<T> + Send + 'static,
) -> Result<T> {
    spawn_blocking(|| operation(Daemon::connect(SOCKET, "/", Box::new(log))?)).await?
}

/// Prints what is built and copied, without the output of the builders.
fn print(event: Event<'_>) {
    if !matches!(event, Event::Output(..)) {
        eprintln!("{event}");
    }
}

/// Parses a store path.
pub(crate) fn store_path(path: &Path) -> Result<StorePath> {
    Ok(path.to_string_lossy().parse()?)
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
    output(Command::new("git").args(arguments)).await
}

/// Returns the first seven characters of a commit or a digest.
pub(crate) fn short(id: &str) -> &str {
    id.get(..7).unwrap_or(id)
}
