//! [`Builder`]: a builder's reconciles, each a function of the newest `Declaration` and the
//! `Deploy` fold.
//!
//! A reconcile keeps the out-link of each host the newest `Declaration` assigns this builder and
//! removes every other, so the out-links are a function of that record, and then builds what
//! [`protocol::Folds::unbuilt`] names for this builder. For each host it installs the
//! derivation's closure unless the store holds the system already, builds the derivation rooted
//! at an out-link in the state directory, adds the system's closure to the blob store, and appends
//! a `Deploy`. A failed build appends a `Deploy` holding the error once the journal's forwarder
//! has forwarded the build's log, or after [`FORWARDED`] without it, so on the log a failed
//! build's output precedes its `Deploy` unless the forwarder is that far behind.
//! So does a derivation's closure that fails to install from the providers that were reached,
//! and a built system the blob store fails to take, and an out-link that fails to write. Any
//! other failure, of the daemon's connection, of reaching a provider or of the log, fails the
//! reconcile, so it runs again after a backoff. A `Deploy` the log fails to take is kept and
//! appended by the next reconcile, before anything is built: a build runs once for its record.

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};
use identity::{EndpointId, Host, Id};
use iroh_blobs::api::TempTag;
use jiff::Timestamp;
use log::{Log, Record, Writer};
use nix::{Daemon, System};
use object::Store;
use protocol::{Build, Closure, Declaration, Deploy, Deploys};
use tokio::sync::watch;
use tracing::{info, warn};

use super::backoff::{Backoff, Reconcile};
use super::{DAEMON, Folds, daemon, folded};
use crate::install::{self, Installer};

/// The longest one system takes to build.
const BUILD: Duration = Duration::from_hours(6);

/// The longest a built system's closure takes to enter the blob store.
const ADD: Duration = Duration::from_hours(2);

/// The longest a failed build's `Deploy` waits for the forwarder to forward the build's log. The
/// wait compares two readings of the host's clock: this process's when the build failed, and
/// journald's of the newest entry the forwarder has forwarded.
const FORWARDED: Duration = Duration::from_secs(30);

/// A builder: its host, its directory, the blob store its closures enter, its writer of `Deploy`,
/// the temporary tag holding each host's newest closure until the store tags it, each `Deploy`
/// the log is yet to take, and the journal time of the newest entry the forwarder has forwarded.
#[derive(Debug)]
pub(crate) struct Builder {
    host: Id<Host>,
    dir: PathBuf,
    store: Store,
    writer: Writer<Deploy>,
    tags: BTreeMap<Id<Host>, TempTag>,
    pending: BTreeMap<Id<Host>, Deploy>,
    forwarded: watch::Receiver<Timestamp>,
    installer: Installer,
}

impl Builder {
    /// Returns the builder `host`, keeping its out-links below `state`, adding closures to `store`,
    /// appending to `log`, reading from `forwarded` how far the journal's forwarder has come, and
    /// installing derivations with `installer`.
    ///
    /// # Errors
    ///
    /// Its directory failing to be created.
    pub(crate) fn new(
        host: Id<Host>,
        state: &Path,
        store: Store,
        log: &Log,
        forwarded: watch::Receiver<Timestamp>,
        installer: Installer,
    ) -> Result<Builder> {
        let dir = state.join("builder");
        fs_err::create_dir_all(dir.join("systems"))?;
        Ok(Builder {
            host,
            dir,
            store,
            writer: log.writer(),
            tags: BTreeMap::new(),
            pending: BTreeMap::new(),
            forwarded,
            installer,
        })
    }

    /// Reconciles on `folds` ([`Backoff::run`]).
    ///
    /// # Errors
    ///
    /// A fold ending.
    pub(crate) async fn run(mut self, mut folds: Folds) -> Result<Infallible> {
        Backoff::default().run(&mut self, &mut folds).await
    }

    /// Builds each host [`protocol::Folds::unbuilt`] names for this builder through `daemon`,
    /// appends its `Deploy`, and returns from each append once the deploy fold holds it. An
    /// installation or a build ends, and the reconcile with it, once the newest `Declaration`
    /// names its system for no host (`Declaration::names`).
    ///
    /// # Errors
    ///
    /// The fold failing to hold an appended `Deploy`, and any failure but a build's own.
    async fn reconcile_through(&mut self, folds: &mut Folds, daemon: &mut Daemon) -> Result<()> {
        let Some(declaration) = folds.declaration() else {
            return Ok(());
        };
        self.unlink(&declaration.payload)?;
        self.pending
            .retain(|_, deploy| deploy.declaration == declaration.offset);
        self.deliver(&declaration, &mut folds.deploys).await?;
        let builder = self.host;
        let unbuilt = folds.read(&declaration, |folds| {
            let unbuilt = folds.unbuilt(builder).into_iter();
            unbuilt
                .map(|(host, build)| (host, build.clone()))
                .collect::<Vec<_>>()
        });
        let providers: Vec<EndpointId> = install::providers(&declaration)
            .chain([declaration.author])
            .collect();
        for (host, build) in unbuilt {
            let built = self.build(host, &build, &providers, daemon);
            let mut newest = folds.declarations.clone();
            let system = build.system();
            let undeclared = newest.wait_for(|newest| {
                let named = newest.as_ref().map(|newest| newest.payload.names(&system));
                named != Some(true)
            });
            let built = tokio::select! {
                built = built => built?,
                _ = undeclared => {
                    info!(%host, "the newest declaration names the system for no host; leaving the build");
                    return Ok(());
                }
            };
            let result = match built {
                Ok(system) => match self.add(&system, daemon).await? {
                    Ok((closure, tag)) => {
                        self.tags.insert(host, tag);
                        info!(%host, %system, "built");
                        Ok(closure)
                    }
                    Err(error @ closure::Error::Object(_)) => {
                        warn!(%host, %system, %error, "adding the built system to the blob store");
                        Err(format!("adding {system} to the blob store: {error}"))
                    }
                    Err(error) => return Err(error.into()),
                },
                Err(error) => {
                    let failed = Timestamp::now();
                    warn!(%host, %error, "building");
                    let forwarded = self.forwarded.wait_for(|forwarded| *forwarded >= failed);
                    if tokio::time::timeout(FORWARDED, forwarded).await.is_err() {
                        warn!(%host, bound = ?FORWARDED, "the build's output is yet to be forwarded");
                    }
                    Err(error)
                }
            };
            let deploy = Deploy {
                host,
                declaration: declaration.offset,
                result,
            };
            self.pending.insert(host, deploy);
            self.deliver(&declaration, &mut folds.deploys).await?;
        }
        Ok(())
    }

    /// Appends each `Deploy` the log is yet to take, and returns from each once the deploy fold
    /// holds it. A `Deploy` whose append fails stays for the next reconcile.
    ///
    /// # Errors
    ///
    /// The log refusing or failing to answer an append, and the fold failing to hold one.
    async fn deliver(
        &mut self,
        declaration: &Record<Declaration>,
        deploys: &mut watch::Receiver<Deploys>,
    ) -> Result<()> {
        while let Some((&host, deploy)) = self.pending.first_key_value() {
            let offset = self.writer.append(deploy).await?;
            info!(%host, %offset, result = ?deploy.result, "deployed");
            let holds = |deploys: &Deploys| {
                let held = deploys.get(declaration, host);
                held.is_some_and(|held| held.offset >= offset)
            };
            folded(deploys, holds).await?;
            self.pending.remove(&host);
        }
        Ok(())
    }

    /// Removes each out-link whose host `declaration`, the newest, assigns to another builder or
    /// to none: the collector then takes a system this builder no longer builds, as the blob
    /// store's takes a closure it no longer tags.
    ///
    /// # Errors
    ///
    /// The directory failing to read, and a link failing to be removed.
    fn unlink(&self, declaration: &Declaration) -> Result<()> {
        let assigned: BTreeSet<String> = declaration
            .assigned(self.host)
            .map(|(host, _)| host.to_string())
            .collect();
        for entry in fs_err::read_dir(self.dir.join("systems"))? {
            let entry = entry?;
            let kept = entry
                .file_name()
                .to_str()
                .is_some_and(|name| assigned.contains(name));
            if !kept {
                fs_err::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    /// Adds the closure of `system` to the blob store, and returns it with the tag that holds it.
    ///
    /// # Errors
    ///
    /// The addition outlasting [`ADD`].
    async fn add(
        &self,
        system: &System,
        daemon: &mut Daemon,
    ) -> Result<closure::Result<(Closure, TempTag)>> {
        let added = closure::add(&self.store, system.store_path(), daemon);
        tokio::time::timeout(ADD, added)
            .await
            .with_context(|| format!("adding {system} to the blob store outlasted {ADD:?}"))
    }

    /// Installs the closure of `build`'s derivation from `providers` unless the store holds its
    /// system, and builds the system, rooted at `host`'s out-link. Returns inside `Ok` the failure
    /// a `Deploy` records: the daemon refusing the build, the out-link failing to write, the
    /// build outlasting [`BUILD`], or the derivation's closure failing to install from providers
    /// that were reached.
    ///
    /// # Errors
    ///
    /// Any other failure, which fails the reconcile: an installation that [`retries`], the
    /// daemon's connection breaking, or its answer outlasting [`DAEMON`].
    async fn build(
        &self,
        host: Id<Host>,
        build: &Build,
        providers: &[EndpointId],
        daemon: &mut Daemon,
    ) -> Result<Result<System, String>> {
        let derivation = &build.derivation;
        let held = daemon.query_path_info(derivation.out_path());
        let held = tokio::time::timeout(DAEMON, held)
            .await
            .with_context(|| format!("the nix daemon's answer outlasted {DAEMON:?}"))??;
        if held.is_none() {
            let installed = self
                .installer
                .install(
                    derivation.drv_path(),
                    build.closure,
                    providers.to_vec(),
                    daemon,
                )
                .await;
            match installed {
                Ok(()) => {}
                Err(error) if retries(&error) => return Err(error),
                Err(error) => return Ok(Err(format!("{error:#}"))),
            }
        }
        let out_link = self.dir.join("systems").join(host.to_string());
        let built = derivation.build(daemon, &out_link);
        match tokio::time::timeout(BUILD, built).await {
            Ok(Ok(system)) => Ok(Ok(system)),
            Ok(Err(error @ (nix::Error::Refused { .. } | nix::Error::OutLink { .. }))) => {
                Ok(Err(format!("{:#}", anyhow::Error::from(error))))
            }
            Ok(Err(error)) => Err(error.into()),
            Err(_) => Ok(Err(format!(
                "building {} outlasted {BUILD:?}",
                derivation.out_path()
            ))),
        }
    }
}

impl Reconcile for Builder {
    const TASK: &'static str = "builder";

    /// Reconciles through a new connection to the nix daemon ([`Builder::reconcile_through`]).
    async fn reconcile(&mut self, folds: &mut Folds) -> Result<()> {
        let mut daemon = daemon().await?;
        self.reconcile_through(folds, &mut daemon).await
    }
}

/// Returns whether an installation that failed with `error` is tried again as it is: a provider
/// was unreachable or none is named, the daemon's connection failed, or the installation
/// outlasted its bound. Any other failure stands until the closure is published again: a
/// provider that was reached lacks the closure, or the closure fails to read or to install.
fn retries(error: &anyhow::Error) -> bool {
    !matches!(
        error.downcast_ref::<closure::Error>(),
        Some(
            closure::Error::Object(object::Error::Store(_))
                | closure::Error::Fetch { .. }
                | closure::Error::Metadata { .. }
                | closure::Error::Layout { .. }
                | closure::Error::Nix(nix::Error::Refused { .. } | nix::Error::Source(_))
        )
    )
}

#[cfg(test)]
mod tests {
    use std::process::Stdio;

    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use identity::{Name, SecretKey};
    use iroh::address_lookup::memory::MemoryLookup;
    use iroh::endpoint::presets;
    use iroh::protocol::Router;
    use iroh::{Endpoint, RelayMode};
    use log::server::Server;
    use log::{Log, Offset, Payload as _, Record};
    use nix::{Derivation, StorePath};
    use protocol::{Roles, Statuses, Topology};
    use tokio::process::Command;

    use super::*;

    /// A store in a temporary directory, the daemon serving it over its standard streams, and its
    /// root.
    struct TestStore {
        daemon: Daemon,
        root: PathBuf,
        _dir: tempfile::TempDir,
    }

    impl TestStore {
        async fn new() -> TestStore {
            let dir = tempfile::tempdir().expect("a directory");
            let root = dir.path().canonicalize().expect("the directory's path");
            TestStore {
                daemon: Daemon::spawn(&root).await.expect("the daemon"),
                root,
                _dir: dir,
            }
        }

        /// Instantiates a derivation named `name` whose builder runs `script`.
        async fn derivation(&self, name: &str, script: &str) -> Derivation<System> {
            let expression = format!(
                r#"derivation {{ name = "{name}"; system = builtins.currentSystem; builder = "/bin/sh"; args = [ "-c" "{script}" ]; }}"#
            );
            #[expect(
                clippy::disallowed_methods,
                reason = "the test prepares its fixture with nix's own tools"
            )]
            let drv_path = output(
                Command::new("nix-instantiate")
                    .arg("--store")
                    .arg(&self.root)
                    .args(["--expr", &expression]),
            )
            .await;
            #[expect(
                clippy::disallowed_methods,
                reason = "the test prepares its fixture with nix's own tools"
            )]
            let out_path = output(
                Command::new("nix-store")
                    .arg("--store")
                    .arg(&self.root)
                    .args(["--query", "--outputs", &drv_path.to_string()]),
            )
            .await;
            nix::test_utils::derivation(drv_path, out_path)
        }
    }

    /// Runs `command` and returns the store path it prints.
    async fn output(command: &mut Command) -> StorePath {
        let output = command
            .stderr(Stdio::inherit())
            .output()
            .await
            .expect("runs");
        assert!(output.status.success(), "{command:?}: {}", output.status);
        String::from_utf8(output.stdout)
            .expect("utf-8")
            .trim()
            .parse()
            .expect("a store path")
    }

    /// Returns the key of `seed`.
    fn key(seed: u8) -> SecretKey {
        SecretKey::from_bytes(&[seed; 32])
    }

    /// Returns the id of the key of `seed`.
    fn id(seed: u8) -> Id<Host> {
        key(seed).public().to_string().parse().expect("an id")
    }

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    /// Binds an endpoint under the key of `seed` on loopback alone, finding others through
    /// `lookup`, which finds it.
    async fn endpoint(seed: u8, lookup: &MemoryLookup) -> Endpoint {
        let endpoint = Endpoint::builder(presets::Minimal)
            .secret_key(key(seed))
            .relay_mode(RelayMode::Disabled)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")
            .expect("a loopback address")
            .address_lookup(lookup.clone())
            .bind()
            .await
            .expect("an endpoint");
        lookup.add_endpoint_info(endpoint.addr());
        endpoint
    }

    // A builder keeps the out-link of each host the newest `Declaration` assigns it, and removes
    // the link of a host the declaration assigns to another builder and of a host it no longer
    // names, with whatever else its directory holds.
    #[tokio::test]
    async fn out_links_are_those_of_the_hosts_the_newest_declaration_assigns() {
        let (builder, other, kept, moved, removed) = (id(1), id(2), id(3), id(4), id(5));
        let hosts = [
            ("builder", builder),
            ("other", other),
            ("kept", kept),
            ("moved", moved),
        ];
        let topology = Topology::new(
            hosts
                .into_iter()
                .map(|(text, id)| (name(text), id))
                .collect(),
            Roles::new(
                name("builder"),
                Vec::new(),
                vec![name("builder"), name("other")],
            )
            .expect("the roles"),
            BTreeMap::new(),
        )
        .expect("a topology");
        let build = |host: Id<Host>, builder: Id<Host>| {
            let path = |suffix: &str| -> StorePath {
                let path = format!("/nix/store/{}-{host}{suffix}", "a".repeat(32));
                path.parse().expect("a store path")
            };
            let build = Build {
                derivation: nix::test_utils::derivation(path(".drv"), path("")),
                closure: Closure::from(*host.as_bytes()),
                builder: Some(builder),
            };
            (host, build)
        };
        let declaration = Declaration::new(
            topology,
            BTreeMap::from([build(kept, builder), build(moved, other)]),
        )
        .expect("a declaration");

        let state = tempfile::tempdir().expect("a directory");
        let server =
            Server::open(state.path().join("log"), |_: &EndpointId, _: &str| true).expect("a log");
        let builder_endpoint = endpoint(1, &MemoryLookup::new()).await;
        let log = server.client(&builder_endpoint);
        let (_, forwarded) = watch::channel(Timestamp::MAX);
        let store = Store::memory(&builder_endpoint);
        let installer = Installer::new(builder_endpoint, Some(store.clone()));
        let task = Builder::new(builder, state.path(), store, &log, forwarded, installer)
            .expect("a builder");
        let systems = state.path().join("builder/systems");
        let linked = || -> BTreeSet<String> {
            let entries = fs_err::read_dir(&systems).expect("the out-links");
            let names = entries.map(|entry| entry.expect("an entry").file_name());
            names
                .map(|name| name.to_string_lossy().into_owned())
                .collect()
        };
        for link in [kept.to_string(), moved.to_string(), removed.to_string()] {
            std::os::unix::fs::symlink("/nix/store", systems.join(link)).expect("a link");
        }
        fs_err::write(systems.join(".tmp-left"), "").expect("a file");
        assert_eq!(linked().len(), 4);

        task.unlink(&declaration).expect("the out-links kept");
        assert_eq!(linked(), BTreeSet::from([kept.to_string()]));
    }

    // A `Deploy` the log fails to take, as when it refuses the builder or answers nothing, is
    // kept: the reconcile fails, and the next one appends the `Deploy` before it builds, once.
    // The fold then holds it, so the builder has nothing left to build for its host.
    #[tokio::test]
    async fn deploy_the_log_fails_to_take_is_kept_and_appended_once() {
        let (builder, built) = (id(1), id(2));
        let topology = Topology::new(
            [("builder", builder), ("built", built)]
                .into_iter()
                .map(|(text, id)| (name(text), id))
                .collect(),
            Roles::new(name("builder"), Vec::new(), vec![name("builder")]).expect("the roles"),
            BTreeMap::new(),
        )
        .expect("a topology");
        let path = |suffix: &str| -> StorePath {
            let path = format!("/nix/store/{}-built{suffix}", "a".repeat(32));
            path.parse().expect("a store path")
        };
        let build = Build {
            derivation: nix::test_utils::derivation(path(".drv"), path("")),
            closure: Closure::from(*iroh_blobs::Hash::new(b"built").as_bytes()),
            builder: Some(builder),
        };
        let payload =
            Declaration::new(topology, BTreeMap::from([(built, build)])).expect("a declaration");

        let state = tempfile::tempdir().expect("a directory");
        let taken = Arc::new(AtomicBool::new(false));
        let writes = {
            let taken = Arc::clone(&taken);
            move |_: &EndpointId, topic: &str| {
                topic == Declaration::TOPIC || taken.load(Ordering::SeqCst)
            }
        };
        let server = Server::open(state.path().join("log"), writes).expect("a log");
        let builder_endpoint = endpoint(1, &MemoryLookup::new()).await;
        let log = server.client(&builder_endpoint);
        let appended = server
            .client(&builder_endpoint)
            .writer()
            .append(&payload)
            .await;
        let declaration = Record {
            offset: appended.expect("the declaration"),
            time: "2026-11-01T09:00:00Z".parse().expect("a time"),
            author: builder.into(),
            payload,
        };
        let (_, forwarded) = watch::channel(Timestamp::MAX);
        let store = Store::memory(&builder_endpoint);
        let installer = Installer::new(builder_endpoint, Some(store.clone()));
        let mut task = Builder::new(builder, state.path(), store, &log, forwarded, installer)
            .expect("a builder");
        let mut deploys = log.fold(Deploys::insert).await.expect("the fold");
        let unbuilt = |deploys: &Deploys| {
            let statuses = Statuses::default();
            let folds = protocol::Folds::new(&declaration, deploys, &statuses);
            folds.unbuilt(builder).len()
        };
        assert_eq!(unbuilt(&deploys.borrow()), 1);

        let deploy = Deploy {
            host: built,
            declaration: declaration.offset,
            result: Err("exit 1".to_owned()),
        };
        task.pending.insert(built, deploy.clone());
        let refused = task.deliver(&declaration, &mut deploys).await;
        assert!(refused.is_err(), "the log takes no deploy yet");
        assert_eq!(task.pending.get(&built), Some(&deploy));

        taken.store(true, Ordering::SeqCst);
        let delivered = task.deliver(&declaration, &mut deploys).await;
        delivered.expect("the log takes the deploy");
        assert!(task.pending.is_empty());
        task.deliver(&declaration, &mut deploys)
            .await
            .expect("nothing is left to append");
        let records = log.fold(Vec::<Record<Deploy>>::push).await;
        let records = records.expect("the deploys");
        let appended: Vec<Deploy> = records
            .borrow()
            .iter()
            .map(|record| record.payload.clone())
            .collect();
        assert_eq!(appended, [deploy]);
        assert_eq!(unbuilt(&deploys.borrow()), 0);
    }

    // A build that outlasts the test is under way when a newer `Declaration` arrives that names
    // its system for no host: the reconcile ends, and appends no `Deploy`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs this machine's nix daemon to build"]
    async fn reconcile_leaves_a_build_the_newest_declaration_no_longer_names() {
        let mut builder_store = TestStore::new().await;
        let (builder, slow) = (id(1), id(2));
        let sleeps = builder_store
            .derivation("belmont-builder-sleeps", "while :; do :; done")
            .await;
        let topology = Topology::new(
            [("builder", builder), ("slow", slow)]
                .into_iter()
                .map(|(text, id)| (name(text), id))
                .collect(),
            Roles::new(name("builder"), Vec::new(), vec![name("builder")]).expect("the roles"),
            BTreeMap::new(),
        )
        .expect("a topology");
        let build = Build {
            derivation: sleeps,
            closure: Closure::from(*iroh_blobs::Hash::new(b"sleeps").as_bytes()),
            builder: Some(builder),
        };
        let declaration = |offset: u64, builds: BTreeMap<Id<Host>, Build>| Record {
            offset: Offset::from(offset),
            time: "2026-11-01T09:00:00Z".parse().expect("a time"),
            author: key(9).public(),
            payload: Declaration::new(topology.clone(), builds).expect("a declaration"),
        };
        let first = declaration(0, BTreeMap::from([(slow, build)]));
        let (declared, declarations) = watch::channel(Some(first));

        let state = tempfile::tempdir().expect("a directory");
        let server =
            Server::open(state.path().join("log"), |_: &EndpointId, _: &str| true).expect("a log");
        let lookup = MemoryLookup::new();
        let builder_endpoint = endpoint(1, &lookup).await;
        let log = server.client(&builder_endpoint);
        let store = Store::memory(&builder_endpoint);
        let installer = Installer::new(builder_endpoint, Some(store.clone()));
        let (_, forwarded) = watch::channel(Timestamp::MAX);
        let mut task = Builder::new(builder, state.path(), store, &log, forwarded, installer)
            .expect("a builder");
        let deploys = log.fold(Deploys::insert).await.expect("the fold");
        let statuses = log.fold(Statuses::insert).await.expect("the fold");
        let mut folds = Folds::new(declarations, deploys, statuses);

        let superseding = async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            declared.send_replace(Some(declaration(1, BTreeMap::new())));
        };
        let reconcile = task.reconcile_through(&mut folds, &mut builder_store.daemon);
        let (reconciled, ()) = tokio::join!(
            tokio::time::timeout(Duration::from_secs(30), reconcile),
            superseding
        );
        reconciled
            .expect("the reconcile ends once its build is superseded")
            .expect("the reconcile");
        let records = log
            .fold(Vec::<Record<Deploy>>::push)
            .await
            .expect("the deploys");
        assert!(records.borrow().is_empty(), "{:?}", records.borrow());
    }

    // A `belmont` process evaluates four hosts' systems into its own store and serves two
    // derivation closures; the third host's system is in the builder's store already, and its
    // closure is held nowhere, as is the fourth's, whose system is yet to build. A reconcile
    // installs and builds the first, appends a `Deploy` holding the closure of the system the
    // `Declaration` names, appends a `Deploy` holding the error of the second's failing build,
    // deploys the third without fetching, and appends a `Deploy` holding the error of the
    // fourth's installation, which the provider it reached does not serve. A second reconcile
    // appends nothing.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs this machine's nix daemon to build"]
    async fn reconcile_installs_builds_and_deploys_each_unbuilt_host() {
        let mut process = TestStore::new().await;
        let mut builder_store = TestStore::new().await;
        let (builder, built, failing, held, unserved) = (id(1), id(2), id(3), id(4), id(5));
        let succeeds = process
            .derivation("belmont-builder-succeeds", "echo built > $out")
            .await;
        let fails = process.derivation("belmont-builder-fails", "exit 1").await;
        let lacking = process
            .derivation("belmont-builder-unserved", "echo unserved > $out")
            .await;
        let in_store = builder_store
            .derivation("belmont-builder-held", "echo held > $out")
            .await;
        let out_link = tempfile::tempdir().expect("a directory");
        in_store
            .build(&mut builder_store.daemon, &out_link.path().join("held"))
            .await
            .expect("the held system");

        let lookup = MemoryLookup::new();
        let process_endpoint = endpoint(9, &lookup).await;
        let served = Store::memory(&process_endpoint);
        let (succeeds_closure, _succeeds_tag) =
            closure::add(&served, succeeds.drv_path(), &mut process.daemon)
                .await
                .expect("the closure");
        let (fails_closure, _fails_tag) =
            closure::add(&served, fails.drv_path(), &mut process.daemon)
                .await
                .expect("the closure");
        let router = Router::builder(process_endpoint.clone())
            .accept(object::ALPN, served)
            .spawn();

        let topology = Topology::new(
            [
                ("builder", builder),
                ("built", built),
                ("failing", failing),
                ("held", held),
                ("unserved", unserved),
            ]
            .into_iter()
            .map(|(text, id)| (name(text), id))
            .collect(),
            Roles::new(name("builder"), Vec::new(), vec![name("builder")]).expect("the roles"),
            BTreeMap::new(),
        )
        .expect("a topology");
        let assigned = |derivation: &Derivation<System>, closure: Closure| Build {
            derivation: derivation.clone(),
            closure,
            builder: Some(builder),
        };
        let mut declaration = Record {
            offset: Offset::default(),
            time: "2026-11-01T09:00:00Z".parse().expect("a time"),
            author: process_endpoint.id(),
            payload: Declaration::new(
                topology,
                BTreeMap::from([
                    (built, assigned(&succeeds, succeeds_closure)),
                    (failing, assigned(&fails, fails_closure)),
                    (
                        held,
                        assigned(
                            &in_store,
                            Closure::from(*iroh_blobs::Hash::new(b"held").as_bytes()),
                        ),
                    ),
                    (
                        unserved,
                        assigned(
                            &lacking,
                            Closure::from(*iroh_blobs::Hash::new(b"unserved").as_bytes()),
                        ),
                    ),
                ]),
            )
            .expect("a declaration"),
        };
        // The log authorizes the builder only after the builder is made, as a `Declaration`
        // naming it does on a host's first boot.
        let state = tempfile::tempdir().expect("a directory");
        let authorized = Arc::new(AtomicBool::new(false));
        let declaration_author = declaration.author;
        let writes = {
            let authorized = Arc::clone(&authorized);
            move |author: &EndpointId, topic: &str| {
                (topic == Declaration::TOPIC && *author == declaration_author)
                    || (topic == Deploy::TOPIC
                        && *author == builder.into()
                        && authorized.load(Ordering::SeqCst))
            }
        };
        let server = Server::open(state.path().join("log"), writes).expect("a log");
        let builder_endpoint = endpoint(1, &lookup).await;
        let _log_router = Router::builder(builder_endpoint.clone())
            .accept(log::ALPN, server.clone())
            .spawn();
        declaration.offset = Log::new(process_endpoint.clone(), builder)
            .writer()
            .append(&declaration.payload)
            .await
            .expect("the declaration");
        let declared = declaration.offset;
        let (_declared, declarations) = watch::channel(Some(declaration));
        let log = server.client(&builder_endpoint);
        let store = Store::memory(&builder_endpoint);
        let installer = Installer::new(builder_endpoint, Some(store.clone()));
        let (_, forwarded) = watch::channel(Timestamp::MAX);
        let mut task = Builder::new(builder, state.path(), store, &log, forwarded, installer)
            .expect("a builder");
        authorized.store(true, Ordering::SeqCst);
        let mut records = log
            .fold(Vec::<Record<Deploy>>::push)
            .await
            .expect("the deploys");
        let deploys = log.fold(Deploys::insert).await.expect("the fold");
        let statuses = log.fold(Statuses::insert).await.expect("the fold");
        let mut folds = Folds::new(declarations, deploys, statuses);

        task.reconcile_through(&mut folds, &mut builder_store.daemon)
            .await
            .expect("the reconcile");
        records
            .wait_for(|records| records.len() == 4)
            .await
            .expect("four deploys");
        let appended: BTreeMap<Id<Host>, Deploy> = records
            .borrow_and_update()
            .iter()
            .map(|record| (record.payload.host, record.payload.clone()))
            .collect();
        let closure = appended[&built].result.as_ref().expect("a built system");
        assert_eq!(task.tags[&built].hash(), closure::content(*closure).hash);
        assert_eq!(appended[&built].declaration, declared);
        let built_contents = builder_store
            .daemon
            .query_path_info(succeeds.out_path())
            .await
            .expect("a query");
        assert!(
            built_contents.is_some(),
            "the system is in the builder's store"
        );
        assert!(
            appended[&failing]
                .result
                .as_ref()
                .is_err_and(|error| error.contains("belmont-builder-fails")),
            "{:?}",
            appended[&failing]
        );
        let closure = appended[&held].result.as_ref().expect("the held system");
        assert_eq!(task.tags[&held].hash(), closure::content(*closure).hash);
        assert!(
            appended[&unserved]
                .result
                .as_ref()
                .is_err_and(|error| error.contains("to serve closure")),
            "{:?}",
            appended[&unserved]
        );

        // A second reconcile waits for the fold to hold the last `Deploy`, then has nothing to
        // build.
        task.reconcile_through(&mut folds, &mut builder_store.daemon)
            .await
            .expect("the second reconcile");
        let mut writer = log.writer::<Deploy>();
        let sentinel = Deploy {
            host: builder,
            declaration: declared,
            result: Err("a sentinel".to_owned()),
        };
        writer.append(&sentinel).await.expect("the sentinel");
        records
            .wait_for(|records| records.len() >= 5)
            .await
            .expect("the sentinel folds");
        let after: Vec<Deploy> = records
            .borrow()
            .iter()
            .skip(4)
            .map(|record| record.payload.clone())
            .collect();
        assert_eq!(after, [sentinel], "a second reconcile appends nothing");
        router.shutdown().await.expect("the router stops");
    }
}
