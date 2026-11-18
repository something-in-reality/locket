//! [`Builder`]: a builder's reconciles, each a function of the newest `Declaration` and the
//! `Deploy` fold.
//!
//! A reconcile builds what `Deploys::unbuilt` names for this builder. For each host it installs the
//! derivation's closure unless the store holds the system already, builds the derivation rooted
//! at an out-link in the state directory, adds the system's closure to the blob store, and appends
//! a `Deploy`. A failed build appends a `Deploy` holding the error once the journal's forwarder
//! has forwarded the build's log, or after [`FORWARDED`] without it, so on the log a failed
//! build's output precedes its `Deploy` unless the forwarder is that far behind.
//! So does a derivation's closure that fails to install from the providers that were reached,
//! and a built system the blob store fails to take. Any other failure, of the daemon's
//! connection, of reaching a provider or of the log, fails the reconcile and appends nothing,
//! so it runs again after a backoff.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};
use identity::{EndpointId, Host, Id};
use iroh_blobs::api::TempTag;
use jiff::Timestamp;
use log::{Log, Offset, Writer};
use nix::{Daemon, System};
use object::Closure;
use object::server::Store;
use protocol::{Build, Deploy, Deploys};
use tokio::sync::watch;
use tracing::{info, warn};

use super::Declarations;
use super::backoff::Backoff;
use super::install::{self, Installer};

/// The longest the deploy fold takes to hold a `Deploy` this builder appended.
const FOLDED: Duration = Duration::from_mins(1);

/// The longest one system takes to build.
const BUILD: Duration = Duration::from_hours(6);

/// The longest a failed build's `Deploy` waits for the forwarder to forward the build's log.
const FORWARDED: Duration = Duration::from_secs(30);

/// A builder: its host, its directory, the blob store its closures enter, its writer of `Deploy`,
/// the temporary tag holding each host's newest closure until the store tags it, and the
/// journal time of the newest entry the forwarder has forwarded.
#[derive(Debug)]
pub(crate) struct Builder {
    host: Id<Host>,
    dir: PathBuf,
    store: Store,
    writer: Writer<Deploy>,
    appended: Option<(Id<Host>, Offset)>,
    tags: BTreeMap<Id<Host>, TempTag>,
    forwarded: watch::Receiver<Timestamp>,
}

impl Builder {
    /// Returns the builder `host`, keeping its out-links below `state`, adding closures to `store`,
    /// appending to `log`, and reading from `forwarded` how far the journal's forwarder has come.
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
    ) -> Result<Builder> {
        let dir = state.join("builder");
        fs_err::create_dir_all(dir.join("systems"))?;
        Ok(Builder {
            host,
            dir,
            store,
            writer: log.writer(),
            appended: None,
            tags: BTreeMap::new(),
            forwarded,
        })
    }

    /// Reconciles on each change of the newest `Declaration` or the `Deploy` fold, installing
    /// derivations with `installer`.
    ///
    /// # Errors
    ///
    /// A fold ending.
    pub(crate) async fn run(
        mut self,
        installer: Installer,
        mut declarations: Declarations,
        mut deploys: watch::Receiver<Deploys>,
    ) -> Result<Infallible> {
        let mut backoff = Backoff::default();
        loop {
            let reconciled = async {
                let mut daemon = Daemon::connect().await?;
                self.reconcile(&installer, &declarations, &deploys, &mut daemon)
                    .await
            };
            let reconciled = reconciled.await;
            let changed = async {
                tokio::select! {
                    changed = declarations.changed() => changed,
                    changed = deploys.changed() => changed,
                }
                .context("a fold ended")
            };
            backoff.next("builder", reconciled, changed).await?;
        }
    }

    /// Waits for the deploy fold to hold this builder's last `Deploy`, then builds each host
    /// `Deploys::unbuilt` names for this builder through `daemon` and appends its `Deploy`. An
    /// installation or a build ends, and the reconcile with it, once the newest `Declaration`
    /// names its derivation for no host.
    ///
    /// # Errors
    ///
    /// The fold failing to hold the last `Deploy`, and any failure but a build's own.
    async fn reconcile(
        &mut self,
        installer: &Installer,
        declarations: &Declarations,
        deploys: &watch::Receiver<Deploys>,
        daemon: &mut Daemon,
    ) -> Result<()> {
        if let Some((host, offset)) = self.appended.take() {
            let mut deploys = deploys.clone();
            let folded = deploys.wait_for(|deploys| {
                let declaration = declarations.borrow();
                declaration.as_ref().is_none_or(|declaration| {
                    deploys
                        .get(declaration, host)
                        .is_some_and(|deploy| deploy.offset >= offset)
                })
            });
            tokio::time::timeout(FOLDED, folded)
                .await
                .context("the deploy fold holding this builder's last `Deploy`")?
                .context("the deploy fold ended")?;
        }
        let (declaration, unbuilt, providers) = {
            let declaration = declarations.borrow();
            let Some(declaration) = declaration.as_ref() else {
                return Ok(());
            };
            let unbuilt: Vec<(Id<Host>, Build)> = deploys
                .borrow()
                .unbuilt(declaration, self.host)
                .into_iter()
                .map(|(host, build)| (host, build.clone()))
                .collect();
            let providers = install::providers(Some(declaration), Some(declaration.author));
            (declaration.offset, unbuilt, providers)
        };
        for (host, build) in unbuilt {
            let built = self.build(host, &build, installer, &providers, daemon);
            let mut newest = declarations.clone();
            let undeclared = newest.wait_for(|newest| {
                let builds = newest.as_ref().map(|newest| &newest.payload.builds);
                !builds.is_some_and(|builds| {
                    let mut declared = builds.values().map(|declared| &declared.derivation);
                    declared.any(|declared| *declared == build.derivation)
                })
            });
            let built = tokio::select! {
                built = built => built?,
                _ = undeclared => {
                    info!(%host, "the newest declaration names another derivation; leaving the build");
                    return Ok(());
                }
            };
            let result = match built {
                Ok(system) => match self.store.add(system.store_path(), daemon).await {
                    Ok(tag) => {
                        let closure = Closure::from(tag.hash());
                        self.tags.insert(host, tag);
                        info!(%host, %system, "built");
                        Ok(closure)
                    }
                    Err(error @ object::Error::Store(_)) => {
                        warn!(%host, %system, %error, "adding the built system to the blob store");
                        Err(format!("adding {system} to the blob store: {error}"))
                    }
                    Err(error) => return Err(error.into()),
                },
                Err(error) => {
                    let failed = Timestamp::now();
                    warn!(%host, %error, "building");
                    let forwarded = self.forwarded.wait_for(|forwarded| *forwarded >= failed);
                    tokio::time::timeout(FORWARDED, forwarded).await.ok();
                    Err(error)
                }
            };
            let deploy = Deploy {
                host,
                declaration,
                result,
            };
            let offset = self.writer.append(&deploy).await?;
            self.appended = Some((host, offset));
            info!(%host, %offset, result = ?deploy.result, "deployed");
        }
        Ok(())
    }

    /// Installs the closure of `build`'s derivation from `providers` unless the store holds its
    /// system, and builds the system, rooted at `host`'s out-link. Returns inside `Ok` the failure
    /// a `Deploy` records: the daemon refusing the build, the build outlasting [`BUILD`], or the
    /// derivation's closure failing to install from providers that were reached.
    ///
    /// # Errors
    ///
    /// Any other failure, which fails the reconcile: an installation that [`retries`], or the
    /// daemon's connection breaking.
    async fn build(
        &self,
        host: Id<Host>,
        build: &Build,
        installer: &Installer,
        providers: &[EndpointId],
        daemon: &mut Daemon,
    ) -> Result<Result<System, String>> {
        let derivation = &build.derivation;
        if daemon
            .query_path_info(derivation.out_path())
            .await?
            .is_none()
        {
            let installed = installer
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
            Ok(Err(refused @ nix::Error::Refused { .. })) => Ok(Err(refused.to_string())),
            Ok(Err(error)) => Err(error.into()),
            Err(_) => Ok(Err(format!(
                "building {} outlasted {BUILD:?}",
                derivation.out_path()
            ))),
        }
    }
}

/// Returns whether an installation that failed with `error` is tried again as it is: a provider
/// was unreachable or none is named, the daemon's connection failed, or the installation
/// outlasted its bound. Any other failure stands until the closure is published again: a
/// provider that was reached lacks the closure, or the closure fails to read or to install.
fn retries(error: &anyhow::Error) -> bool {
    !matches!(
        error.downcast_ref::<object::Error>(),
        Some(
            object::Error::Fetch { .. }
                | object::Error::Metadata { .. }
                | object::Error::Layout { .. }
                | object::Error::Store(_)
                | object::Error::Nix(nix::Error::Refused { .. } | nix::Error::Source(_))
        )
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::process::Stdio;

    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use identity::{Name, SecretKey};
    use iroh::address_lookup::memory::MemoryLookup;
    use iroh::endpoint::presets;
    use iroh::protocol::Router;
    use iroh::{Endpoint, RelayMode};
    use log::server::Server;
    use log::{Payload as _, Record};
    use nix::{Derivation, StorePath};
    use protocol::{Declaration, Roles, Topology};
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

        /// Instantiates a derivation named `name` whose builder runs `script`.
        async fn derivation(&self, name: &str, script: &str) -> Derivation<System> {
            let expression = format!(
                r#"derivation {{ name = "{name}"; system = "{}-linux"; builder = "/bin/sh"; args = [ "-c" "{script}" ]; }}"#,
                std::env::consts::ARCH
            );
            let drv_path = output(
                Command::new("nix-instantiate")
                    .arg("--store")
                    .arg(&self.root)
                    .args(["--expr", &expression]),
            )
            .await;
            let out_path = output(
                Command::new("nix-store")
                    .arg("--store")
                    .arg(&self.root)
                    .args(["--query", "--outputs", &drv_path.to_string()]),
            )
            .await;
            Derivation::new(drv_path, out_path)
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

    // A build that outlasts the test is under way when a newer `Declaration` arrives that names
    // its derivation for no host: the reconcile ends, and appends no `Deploy`.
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
            Roles {
                log: name("builder"),
                object: BTreeSet::new(),
                builder: vec![name("builder")],
            },
        )
        .expect("a topology");
        let build = Build {
            derivation: sleeps,
            closure: Closure::from(iroh_blobs::Hash::new(b"sleeps")),
            builder: Some(name("builder")),
        };
        let declaration = |offset: u64, builds: BTreeMap<Name, Build>| Record {
            offset: Offset::from(offset),
            time: "2026-11-01T09:00:00Z".parse().expect("a time"),
            author: key(9).public(),
            payload: Declaration {
                topology: topology.clone(),
                builds,
            },
        };
        let first = declaration(0, BTreeMap::from([(name("slow"), build)]));
        let (declared, declarations) = watch::channel(Some(first));

        let state = tempfile::tempdir().expect("a directory");
        let server =
            Server::open(state.path().join("log"), |_: &EndpointId, _: &str| true).expect("a log");
        let log = server.client(builder.into());
        let lookup = MemoryLookup::new();
        let store = Store::memory();
        let installer = Installer::new(endpoint(1, &lookup).await, Some(store.clone()));
        let (_, forwarded) = watch::channel(Timestamp::MAX);
        let mut task =
            Builder::new(builder, state.path(), store, &log, forwarded).expect("a builder");
        let deploys = log.fold(Deploys::insert).await.expect("the fold");

        let superseding = async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            declared.send_replace(Some(declaration(1, BTreeMap::new())));
        };
        let reconcile = task.reconcile(
            &installer,
            &declarations,
            &deploys,
            &mut builder_store.daemon,
        );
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
        let served = Store::memory();
        let succeeds_tag = served
            .add(succeeds.drv_path(), &mut process.daemon)
            .await
            .expect("the closure");
        let fails_tag = served
            .add(fails.drv_path(), &mut process.daemon)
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
            Roles {
                log: name("builder"),
                object: BTreeSet::new(),
                builder: vec![name("builder")],
            },
        )
        .expect("a topology");
        let assigned = |derivation: &Derivation<System>, closure: Closure| Build {
            derivation: derivation.clone(),
            closure,
            builder: Some(name("builder")),
        };
        let mut declaration = Record {
            offset: Offset::default(),
            time: "2026-11-01T09:00:00Z".parse().expect("a time"),
            author: process_endpoint.id(),
            payload: Declaration {
                topology,
                builds: BTreeMap::from([
                    (
                        name("built"),
                        assigned(&succeeds, Closure::from(succeeds_tag.hash())),
                    ),
                    (
                        name("failing"),
                        assigned(&fails, Closure::from(fails_tag.hash())),
                    ),
                    (
                        name("held"),
                        assigned(&in_store, Closure::from(iroh_blobs::Hash::new(b"held"))),
                    ),
                    (
                        name("unserved"),
                        assigned(&lacking, Closure::from(iroh_blobs::Hash::new(b"unserved"))),
                    ),
                ]),
            },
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
        declaration.offset = server
            .client(declaration.author)
            .writer()
            .append(&declaration.payload)
            .await
            .expect("the declaration");
        let declared = declaration.offset;
        let (_declared, declarations) = watch::channel(Some(declaration));
        let log = server.client(builder.into());
        let builder_endpoint = endpoint(1, &lookup).await;
        let store = Store::memory();
        let installer = Installer::new(builder_endpoint, Some(store.clone()));
        let (_, forwarded) = watch::channel(Timestamp::MAX);
        let mut task =
            Builder::new(builder, state.path(), store, &log, forwarded).expect("a builder");
        authorized.store(true, Ordering::SeqCst);
        let mut records = log
            .fold(Vec::<Record<Deploy>>::push)
            .await
            .expect("the deploys");
        let deploys = log.fold(Deploys::insert).await.expect("the fold");

        task.reconcile(
            &installer,
            &declarations,
            &deploys,
            &mut builder_store.daemon,
        )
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
        assert_eq!(task.tags[&built].hash(), (*closure).into());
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
        assert_eq!(task.tags[&held].hash(), (*closure).into());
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
        task.reconcile(
            &installer,
            &declarations,
            &deploys,
            &mut builder_store.daemon,
        )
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
