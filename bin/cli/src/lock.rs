//! `belmont lock`: check, resolve, seal, publish.
//!
//! It locks the declaration and writes its resolutions, then evaluates every host's system to its
//! derivation and adds the derivation's closure to a store in memory, then publishes: it serves
//! those closures, appends a `Declaration` naming each host's build, and waits until an object
//! host holds every closure the record names.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use futures_util::future::{join_all, select_ok, try_join_all};
use identity::Name;
use iroh::protocol::Router;
use iroh_blobs::api::TempTag;
use lock::{Manifest, Pin};
use log::Offset;
use nix::{Daemon, Derivation, System};
use object::Closure;
use object::server::Store;
use protocol::{Build, Declaration};

use crate::operator::{Operator, answer};
use crate::pin;
use crate::settings::Settings;

/// How long an object host has to take the closures a `Declaration` names.
const HOLD: Duration = Duration::from_secs(300);

/// Locks, checks and publishes the declaration `settings` names.
pub(crate) async fn run(settings: &Settings) -> Result<()> {
    let (_, dir) = settings.cluster()?;
    let root = settings.root()?;
    let manifest = Manifest::open(&dir).with_context(|| format!("reading {}", dir.display()))?;
    let belmont = pin::belmont(manifest.belmont())?;
    let declaration = manifest
        .lock(&root, belmont, Pin::resolve)
        .await
        .with_context(|| format!("locking {}", dir.display()))?;
    println!("locked {}", dir.display());

    let mut daemon = Daemon::connect()
        .await
        .context("connecting to the local nix daemon")?;
    let cluster = build::Cluster::open(&mut daemon, &settings.infra, declaration.name())
        .await
        .with_context(|| format!("adding {} to the nix store", settings.infra.display()))?;
    let store = Store::memory();
    let mut builds = BTreeMap::new();
    let mut held = Vec::new();
    for host in cluster.declaration().hosts() {
        let unpublished = || {
            format!(
                "evaluating host `{}`; the lock files are written, and nothing was published",
                host.name()
            )
        };
        let derivation = cluster.system(host).await.with_context(unpublished)?;
        let builder = cluster
            .declaration()
            .builder(host)
            .map(|builder| builder.name().clone());
        let (build, tag) = add(&store, derivation, builder, &mut daemon)
            .await
            .with_context(unpublished)?;
        println!(
            "evaluated {} {} as {}",
            host.name(),
            build.derivation.out_path(),
            build.closure
        );
        builds.insert(host.name().clone(), build);
        held.push(tag);
    }

    let operator = Operator::new(declaration, &root).await?;
    let unpublished = "the lock files are written, and nothing was published; run `belmont lock` \
                       again once the cluster answers";
    let router = Router::builder(operator.endpoint().clone())
        .accept(object::ALPN, store.clone())
        .spawn();
    let holders = reachable(&operator).await.context(unpublished)?;
    let closures: BTreeSet<Closure> = builds.values().map(|build| build.closure).collect();
    let record = Declaration {
        topology: operator.declaration.topology().clone(),
        builds,
    };
    let offset = append(&operator, &record).await.context(unpublished)?;
    println!("appended {record} at offset {offset}");

    let (store, endpoint, closures) = (&store, operator.endpoint(), &closures);
    let observed = holders.iter().map(|(name, id)| {
        Box::pin(async move {
            let held = closures
                .iter()
                .map(|closure| store.observe(*closure, endpoint, *id));
            try_join_all(held)
                .await
                .with_context(|| format!("object host `{name}`"))?;
            Ok::<_, anyhow::Error>(name)
        })
    });
    let held_by = tokio::time::timeout(HOLD, select_ok(observed))
        .await
        .map_err(|_| anyhow!("no object host took them within {} s", HOLD.as_secs()))
        .and_then(|held| held.map(|(name, _)| name))
        .with_context(|| {
            format!(
                "the declaration at offset {offset} names {} closures",
                closures.len()
            )
        })?;
    println!(
        "published {} closures; object host `{held_by}` holds them",
        closures.len()
    );
    drop(held);
    router.shutdown().await.ok();
    Ok(())
}

/// Adds the closure of `derivation`'s `.drv` file to `store` from the store `daemon` holds, and
/// returns the host's build, built by `builder`, with the temporary tag that holds the closure.
async fn add(
    store: &Store,
    derivation: Derivation<System>,
    builder: Option<Name>,
    daemon: &mut Daemon,
) -> Result<(Build, TempTag)> {
    let tag = store
        .add(derivation.drv_path(), daemon)
        .await
        .with_context(|| format!("adding the closure of {}", derivation.drv_path()))?;
    let build = Build {
        derivation,
        closure: Closure::from(tag.hash()),
        builder,
    };
    Ok((build, tag))
}

/// Appends `record` to the cluster's log within [`answer`]'s bound, and returns its offset.
async fn append(operator: &Operator, record: &Declaration) -> Result<Offset> {
    let (log, name) = operator.log();
    let mut writer = log.writer();
    let host = format!("the log's host `{name}`");
    let offset = answer(&host, writer.append(record)).await?;
    offset.with_context(|| format!("appending the declaration to {host}"))
}

/// Returns each object host that answers on the object store's protocol within [`answer`]'s
/// bound, by name.
async fn reachable(operator: &Operator) -> Result<Vec<(Name, identity::EndpointId)>> {
    let topology = operator.declaration.topology();
    let attempts = topology.roles().object.iter().map(|name| async move {
        let id = topology.hosts()[name].into();
        let host = format!("object host `{name}`");
        let connected = answer(&host, operator.endpoint().connect(id, object::ALPN))
            .await
            .and_then(|connected| connected.with_context(|| host.clone()));
        (name.clone(), id, connected)
    });
    let mut reachable = Vec::new();
    let mut refusals = Vec::new();
    for (name, id, connected) in join_all(attempts).await {
        match connected {
            Ok(_) => reachable.push((name, id)),
            Err(error) => refusals.push(format!("{error:#}")),
        }
    }
    if reachable.is_empty() {
        bail!("no object host answered: {}", refusals.join("; "));
    }
    Ok(reachable)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::process::Stdio;

    use identity::{Root, Seed};
    use nix::StorePath;
    use tokio::process::{Child, Command};

    use super::*;

    /// A store in a temporary directory, the daemon serving it over its standard streams, and its
    /// root.
    struct TestStore {
        daemon: Daemon,
        root: PathBuf,
        _process: Child,
        _dir: tempfile::TempDir,
    }

    impl TestStore {
        async fn new() -> TestStore {
            let dir = tempfile::tempdir().expect("a directory");
            let root = dir.path().canonicalize().expect("the directory's path");
            let mut process = Command::new("nix")
                .args(["--extra-experimental-features", "nix-command"])
                .args(["daemon", "--stdio", "--store"])
                .arg(&root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .expect("nix runs");
            let stream = tokio::io::join(
                process.stdout.take().expect("standard output is piped"),
                process.stdin.take().expect("standard input is piped"),
            );
            TestStore {
                daemon: Daemon::handshake(stream).await.expect("the handshake"),
                root,
                _process: process,
                _dir: dir,
            }
        }

        /// Runs `nix-store` on this store with `arguments`, and returns the store paths it prints.
        async fn query(&self, arguments: &[&str]) -> BTreeSet<StorePath> {
            lines(
                Command::new("nix-store")
                    .arg("--store")
                    .arg(&self.root)
                    .args(arguments),
            )
            .await
        }
    }

    /// Runs `command` and returns the store paths it prints, one per line.
    async fn lines(command: &mut Command) -> BTreeSet<StorePath> {
        let output = command
            .stderr(Stdio::inherit())
            .output()
            .await
            .expect("runs");
        assert!(output.status.success(), "{command:?}: {}", output.status);
        String::from_utf8(output.stdout)
            .expect("utf-8")
            .lines()
            .map(|line| line.parse().expect("a store path"))
            .collect()
    }

    /// Two hosts' systems on two platforms, each built from a dependency of its own platform and
    /// one shared source.
    const SYSTEMS: &str = r#"
      let
        shared = builtins.toFile "shared" "shared";
        dependency = system: derivation {
          name = "dependency-${system}"; inherit system shared;
          builder = "/bin/sh"; args = [ "-c" "echo > $out" ];
        };
        host = system: derivation {
          name = "system-${system}"; inherit system;
          dependency = dependency system;
          builder = "/bin/sh"; args = [ "-c" "echo > $out" ];
        };
      in { x86_64 = host "x86_64-linux"; aarch64 = host "aarch64-linux"; }
    "#;

    // The closure lock publishes for a host, installed into an empty store, is exactly the
    // requisites of the host's derivation, and holds no path of the other host's platform.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs this machine's nix daemon to build"]
    async fn published_closure_is_the_derivations_requisites() {
        let mut evaluated = TestStore::new().await;
        let instantiate = |attribute: &str| {
            let mut command = Command::new("nix-instantiate");
            command
                .arg("--store")
                .arg(&evaluated.root)
                .args(["--expr", SYSTEMS, "--attr", attribute]);
            command
        };
        let drv_path = lines(&mut instantiate("x86_64"))
            .await
            .pop_first()
            .expect("a .drv");
        let other = lines(&mut instantiate("aarch64"))
            .await
            .pop_first()
            .expect("a .drv");
        let out_path = evaluated
            .query(&["--query", "--outputs", &drv_path.to_string()])
            .await
            .pop_first()
            .expect("an output");
        let store = Store::memory();
        let (build, _tag) = add(
            &store,
            Derivation::new(drv_path.clone(), out_path),
            Some("server".parse().expect("a name")),
            &mut evaluated.daemon,
        )
        .await
        .expect("the closure");

        let mut installed = TestStore::new().await;
        store
            .install(build.closure, &mut installed.daemon)
            .await
            .expect("the installation");
        let requisites = evaluated
            .query(&["--query", "--requisites", &drv_path.to_string()])
            .await;
        let held = lines(
            Command::new("nix")
                .args(["--extra-experimental-features", "nix-command"])
                .args(["path-info", "--all", "--store"])
                .arg(&installed.root),
        )
        .await;
        assert_eq!(held, requisites);
        let foreign = evaluated
            .query(&["--query", "--requisites", &other.to_string()])
            .await;
        let shared: Vec<_> = held.intersection(&foreign).collect();
        assert_eq!(shared.len(), 1, "only the shared source: {shared:?}");
        assert!(shared[0].to_string().ends_with("-shared"), "{shared:?}");
    }

    /// lock's fixture infra directory.
    fn fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/lock/tests/fixture")
    }

    /// The root the fixture is locked under: the bytes 0 to 31.
    fn root() -> Seed<Root> {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("seed");
        let hex: String = (0u8..32).map(|byte| format!("{byte:02x}")).collect();
        fs_err::write(&path, hex).expect("the seed");
        Seed::<Root>::load(&path).expect("the root")
    }

    // A belmont built outside the flake has no pin, and refuses before it writes anything.
    #[tokio::test]
    async fn a_belmont_without_a_pin_refuses_and_writes_nothing() {
        let infra = tempfile::tempdir().expect("a directory");
        let dir = infra.path().join("clusters/dev");
        fs_err::create_dir_all(&dir).expect("the cluster");
        fs_err::copy(
            fixture().join("clusters/dev/cluster.toml"),
            dir.join("cluster.toml"),
        )
        .expect("the declaration");
        let settings = Settings {
            infra: infra.path().to_owned(),
            seed: infra.path().join("seed"),
            cluster: None,
        };
        fs_err::write(&settings.seed, "07".repeat(32)).expect("a seed");
        let refused = run(&settings).await.expect_err("no pin");
        assert!(refused.to_string().contains("no pin"), "{refused:#}");
        assert!(!dir.join("cluster.lock").exists());
    }

    // With the log's host unreachable, the append refuses, naming the host.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_unreachable_log_refuses_naming_its_host() {
        let declaration =
            lock::Declaration::open(fixture().join("clusters/dev")).expect("the fixture");
        let record = Declaration {
            topology: declaration.topology().clone(),
            builds: BTreeMap::new(),
        };
        let operator = Operator::new(declaration, &root())
            .await
            .expect("an endpoint");
        let refused = append(&operator, &record).await.expect_err("no log");
        assert!(
            refused
                .to_string()
                .contains("the log's host `local-server`"),
            "{refused:#}"
        );
    }
}
