//! [`Locket`]: a locket of several hosts in one process, each a [`Node`] running [`serve`] on a
//! platform of the test's, with an operator that declares and submits jobs, a unit's [`Client`]
//! attached to a node, and a [`builder::Builder`] run on a node. The `test-utils` feature exports
//! it, for tests of crates that run hosts in one process; a program's build leaves it off.
//!
//! Each node is a machine: a directory, a [`Store`] served on a socket in it, and a daemon on a
//! thread and a runtime of its own, which end with it as a process's tasks end with its exit; the
//! machine starts the daemon again when it ends, as a service manager does. Every endpoint binds
//! on one [`Loopback::stable`] network, so an endpoint bound again keeps its address, or, in a
//! locket made [`Locket::relayed`], on a [`Loopback::relayed`] one. A system is
//! the file [`Composed`] writes: the host and its daemon's configuration. A machine's switch
//! points its link `current` at the system, and starts the daemon again when the system's
//! configuration differs; a system whose host is named `broken` fails to switch, its failure
//! inside `Ok`, as a Mac's does. Tasks back off from [`BACKOFF`], so a scenario takes a second or
//! so.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use client::Client;
use control::admission;
use control::fold::Ref;
use control::job::{Job, Target};
use control::{Build, Declaration, Folds, Grant, Roles, Status, Topology, Unit};
use identity::{Credential, Host, Id, Name, Names, RelayUrl, Root, Seed};
use iroh::protocol::Router;
use log::{Batch, Log, Offset, Payload, Record};
use net::{Endpoint, Loopback};
use nix::test_utils::Store;
use nix::{Daemon, Derivation, Platform as Nix, StorePath, System};
use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, watch};
use tokio::task::AbortHandle;
use tracing::warn;

use crate::platform::{Platform, Reporter, Settings};
use crate::{Config, serve};

/// The first wait after a failed run of a task.
pub const BACKOFF: Duration = Duration::from_millis(50);

/// The longest a scenario waits for the locket to reach a state.
pub const WAIT: Duration = Duration::from_secs(60);

/// What a system is composed of: its host's name and its daemon's configuration, which a
/// machine's switch compares.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Composed {
    /// The host's name.
    pub host: String,
    /// What its daemon reads.
    pub config: Config,
}

impl Composed {
    /// Returns the system at `system` in `store`.
    ///
    /// # Panics
    ///
    /// Panics if the store lacks the system or it is no composed system.
    #[must_use]
    pub fn read(store: &Store, system: &System) -> Composed {
        let contents = store
            .contents(system.store_path())
            .expect("the system held");
        toml::from_str(std::str::from_utf8(&contents).expect("text")).expect("a composed system")
    }

    /// Returns the text of the system's file.
    fn text(&self) -> String {
        toml::to_string(self).expect("a composed system serialises")
    }
}

/// What a machine's service manager wants of its daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Run {
    Serving,
    Restart,
    Stopped,
    Gone,
}

/// A machine's daemon's platform: its directory, its store, and its service manager.
struct Machine {
    dir: PathBuf,
    state: PathBuf,
    secrets: PathBuf,
    store: Store,
    control: Arc<watch::Sender<Run>>,
    reload: watch::Sender<()>,
}

/// Returns the system the machine in `dir` runs, which its file `current` names.
fn running(dir: &Path) -> System {
    let path = fs_err::read_to_string(dir.join("current")).expect("the running system");
    nix::test_utils::system(path.trim().parse().expect("a store path"))
}

impl Platform for Machine {
    fn state(&self) -> &Path {
        &self.state
    }

    fn secrets(&self) -> Option<&Path> {
        Some(&self.secrets)
    }

    /// Appends the `Status` of the system the machine runs, as a Mac's does.
    async fn report(&self, reporter: &mut Reporter<'_>) -> anyhow::Result<System> {
        let running = running(&self.dir);
        reporter
            .append(&Status::new(running.clone(), Ok(())))
            .await?;
        Ok(running)
    }

    /// Points the machine's link at `system`, and has the service manager start the daemon
    /// again when the system's configuration differs from the running one's; a system of the
    /// host `broken` fails to switch.
    async fn switch(
        &self,
        system: &System,
        _: &mut Reporter<'_>,
    ) -> anyhow::Result<Result<(), String>> {
        let target = Composed::read(&self.store, system);
        if target.host == "broken" {
            return Ok(Err(format!("activation of `{system}` failed")));
        }
        let current = Composed::read(&self.store, &running(&self.dir));
        fs_err::write(self.dir.join("current"), system.to_string())?;
        if current.config != target.config {
            self.control.send_replace(Run::Restart);
        }
        Ok(Ok(()))
    }

    fn stop(&self) -> anyhow::Result<impl Future<Output = ()> + Send + 'static> {
        let mut runs = self.control.subscribe();
        Ok(async move {
            runs.wait_for(|run| *run != Run::Serving).await.ok();
        })
    }

    fn reloads(&self) -> anyhow::Result<watch::Receiver<()>> {
        Ok(self.reload.subscribe())
    }
}

/// A host's machine: its id, name, platform, directory and store, its service manager, whether
/// its daemon serves, and its thread.
#[derive(Debug)]
pub struct Node {
    /// The host's id.
    pub id: Id<Host>,
    /// The host's name.
    pub name: Name,
    /// The platform the declaration states for the host.
    pub platform: Nix,
    /// The machine's directory.
    pub dir: PathBuf,
    /// The machine's nix store.
    pub store: Store,
    network: Loopback,
    control: Arc<watch::Sender<Run>>,
    up: watch::Receiver<bool>,
    thread: Option<JoinHandle<()>>,
}

impl Node {
    /// Starts the machine of the host `credential` is of, in `dir`, its daemon stopped, on a
    /// thread named for it.
    fn spawn(credential: Credential<Host>, platform: Nix, dir: &Path, network: &Loopback) -> Node {
        fs_err::create_dir_all(dir.join("state")).expect("the state directory");
        let (id, names) = (credential.seed().id(), credential.names().clone());
        let (control, _) = watch::channel(Run::Stopped);
        let control = Arc::new(control);
        let (serving, up) = watch::channel(false);
        let (stored, store) = std::sync::mpsc::channel();
        let booted = Booted {
            credential,
            dir: dir.to_owned(),
            network: network.clone(),
            control: Arc::clone(&control),
        };
        let thread = std::thread::Builder::new()
            .name(names.host.to_string())
            .spawn(move || {
                let _default = tracing::subscriber::set_default(subscriber());
                runtime().block_on(booted.run(serving, stored));
            })
            .expect("the machine's thread");
        Node {
            id,
            name: names.host,
            platform,
            dir: dir.to_owned(),
            store: store.recv().expect("the machine's store"),
            network: network.clone(),
            control,
            up,
            thread: Some(thread),
        }
    }

    /// Starts the daemon, and returns once it serves.
    ///
    /// # Panics
    ///
    /// Panics if the machine has ended.
    pub async fn start(&self) {
        self.control.send_replace(Run::Serving);
        let mut up = self.up.clone();
        up.wait_for(|up| *up).await.expect("the machine");
    }

    /// Stops the daemon, and returns once it has stopped.
    ///
    /// # Panics
    ///
    /// Panics if the machine has ended.
    pub async fn stop(&self) {
        self.control.send_replace(Run::Stopped);
        let mut up = self.up.clone();
        up.wait_for(|up| !*up).await.expect("the machine");
    }

    /// Returns the system the machine runs.
    #[must_use]
    pub fn running(&self) -> System {
        running(&self.dir)
    }

    /// Returns the credential of the unit `unit` its daemon placed, once it has.
    ///
    /// # Panics
    ///
    /// Panics if the daemon places none within [`WAIT`].
    pub async fn credential(&self, unit: &str) -> Credential<identity::Unit> {
        let path = self.dir.join("secrets/units").join(unit);
        eventually(&format!("the credential of `{unit}`"), || path.exists()).await;
        Credential::read(&path).expect("the unit's credential")
    }

    /// Returns the client of the unit `unit`, joined with the credential the daemon placed.
    ///
    /// # Errors
    ///
    /// What [`client::Builder::connect`] returns.
    pub async fn client(&self, unit: &str) -> client::Result<Client> {
        let credential = self.credential(unit).await;
        Client::builder(credential)
            .loopback(&self.network)
            .connect()
            .await
    }

    /// Runs the unit `builder` of this host until the returned handle drops: a
    /// [`builder::Builder`] on its client, building through the machine's store, started again
    /// while it fails.
    #[must_use]
    pub fn builder(&self) -> Running {
        let (dir, socket) = (self.dir.join("builder"), self.store.socket().to_owned());
        let credential = self.dir.join("secrets/units/builder");
        let network = self.network.clone();
        let task = tokio::spawn(async move {
            loop {
                let ran = async {
                    eventually("the builder's credential", || credential.exists()).await;
                    let credential = Credential::read(&credential).expect("its credential");
                    let client = Client::builder(credential)
                        .loopback(&network)
                        .connect()
                        .await?;
                    let jobs = std::num::NonZeroUsize::MIN;
                    let builder = builder::Builder::new(client, &dir, jobs).nix(&socket);
                    builder.run().await?;
                    anyhow::Ok(())
                };
                if let Err(error) = ran.await {
                    warn!(error = %format_args!("{error:#}"), "the builder failed");
                }
                tokio::time::sleep(BACKOFF).await;
            }
        });
        Running(task.abort_handle())
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.control.send_replace(Run::Gone);
        if let Some(thread) = self.thread.take() {
            thread.join().ok();
        }
    }
}

/// A task of the test's, aborted when dropped.
#[derive(Debug)]
pub struct Running(AbortHandle);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Returns the subscriber of a daemon's thread: its events to standard error, those `RUST_LOG`
/// names, each under the thread's name.
fn subscriber() -> impl tracing::Subscriber + Send + Sync {
    let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| "off".to_owned());
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_thread_names(true)
        .finish()
}

/// Returns a runtime on the current thread.
fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
}

/// A machine's parts, each its own: the host's credential, its directory, the network, and its
/// service manager.
struct Booted {
    credential: Credential<Host>,
    dir: PathBuf,
    network: Loopback,
    control: Arc<watch::Sender<Run>>,
}

impl Booted {
    /// Runs the machine: serves its store, sends it on `stored`, then runs its daemon each time
    /// its service manager asks, on a thread and a runtime of its own, telling `serving` whether
    /// it serves, until the machine is gone. A daemon that fails or crashes starts again after
    /// [`BACKOFF`], and one that ends starts again at once, as systemd's `Restart=always` does.
    async fn run(self, serving: watch::Sender<bool>, stored: std::sync::mpsc::Sender<Store>) {
        let dir = &self.dir;
        let store = Store::serve(&dir.join("nix.sock"));
        stored.send(store.clone()).expect("the test");
        let (reload, _) = watch::channel(());
        let mut runs = self.control.subscribe();
        loop {
            let run = runs.wait_for(|run| matches!(run, Run::Serving | Run::Restart | Run::Gone));
            if run.await.map_or(Run::Gone, |run| *run) == Run::Gone {
                return;
            }
            self.control.send_replace(Run::Serving);
            let config = Composed::read(&store, &running(dir)).config;
            let credential = Credential::<Host>::try_from(self.credential.to_bytes().as_slice())
                .expect("a credential");
            let machine = Machine {
                dir: dir.clone(),
                state: dir.join("state"),
                secrets: dir.join("secrets"),
                store: store.clone(),
                control: Arc::clone(&self.control),
                reload: reload.clone(),
            };
            let settings = Settings {
                nix: store.socket().to_owned(),
                backoff: BACKOFF,
                network: Some(self.network.clone()),
            };
            serving.send_replace(true);
            let (ended, exited) = oneshot::channel();
            let daemon = move || {
                let _default = tracing::subscriber::set_default(subscriber());
                let runtime = runtime();
                let served = runtime.block_on(serve(machine, credential, &config, settings));
                // Every task the daemon spawned ends with its runtime, as with its exit.
                drop(runtime);
                ended.send(served).ok();
            };
            std::thread::Builder::new()
                .name(self.credential.names().host.to_string())
                .spawn(daemon)
                .expect("the daemon's thread");
            let served = exited
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("the daemon crashed")));
            released(&dir.join("state/log/lock")).await;
            released(&dir.join("state/blobs/blobs.db")).await;
            serving.send_replace(false);
            if let Err(error) = served {
                warn!(error = %format_args!("{error:#}"), "the daemon failed");
                tokio::time::sleep(BACKOFF).await;
            }
        }
    }
}

/// A locket in one process: its directory, the root and locket seeds, the network every endpoint
/// binds on and the relay the locket states, its nodes by name, and an operator: its log, and its
/// blob store and nix store, from which it serves each closure it names.
#[derive(Debug)]
pub struct Locket {
    /// The nodes, by name.
    pub hosts: BTreeMap<String, Node>,
    network: Loopback,
    relay: Option<RelayUrl>,
    root: Seed<Root>,
    log: Log,
    operator: Endpoint,
    blobs: blob::Store,
    store: Store,
    _router: Router,
    dir: tempfile::TempDir,
}

impl Locket {
    /// The locket's name.
    pub const NAME: &'static str = "test";

    /// Returns a locket of a node for each of `hosts`, by name and the platform the declaration
    /// states for it, each stopped.
    ///
    /// # Panics
    ///
    /// Panics if a name is not one or an endpoint cannot bind.
    pub async fn new(hosts: &[(&str, Nix)]) -> Locket {
        Locket::on(hosts, &[], None, Loopback::stable()).await
    }

    /// Returns a locket of a node for each of `hosts`, as [`Locket::new`], whose endpoints reach
    /// each other through relays alone: the locket's `relay`, and `fallback` in place of n0's.
    /// Each host's credential states the relay and names `stores` its store hosts, as the
    /// credential `deploy` stamps onto a base image does.
    ///
    /// # Panics
    ///
    /// Panics if a name is not one or an endpoint cannot bind.
    pub async fn relayed(
        hosts: &[(&str, Nix)],
        stores: &[&str],
        relay: RelayUrl,
        fallback: RelayUrl,
    ) -> Locket {
        Locket::on(hosts, stores, Some(relay), Loopback::relayed([fallback])).await
    }

    /// Returns a locket of `hosts` on `network`, each credential naming `stores` and stating
    /// `relay`.
    async fn on(
        hosts: &[(&str, Nix)],
        stores: &[&str],
        relay: Option<RelayUrl>,
        network: Loopback,
    ) -> Locket {
        let dir = tempfile::tempdir().expect("a directory");
        let root = Seed::<Root>::generate();
        let seed = root.child(&name(Locket::NAME));
        let stores: Vec<Name> = stores.iter().map(|host| name(host)).collect();
        let nodes = hosts.iter().map(|(host, platform)| {
            let names = Names {
                locket: name(Locket::NAME),
                host: name(host),
            };
            let credential = Credential::new(&root, names, &stores, relay.clone());
            let at = dir.path().join("hosts").join(host);
            let node = Node::spawn(credential, *platform, &at, &network);
            ((*host).to_owned(), node)
        });
        let hosts: BTreeMap<String, Node> = nodes.collect();
        let stores: Vec<Id<Host>> = hosts.values().map(|node| node.id).collect();
        // The operator serves its closures to every peer, as builders and store hosts fetch them.
        let operator = admission::operator(&seed, relay.clone())
            .loopback(&network)
            .admit(net::Open)
            .bind()
            .await;
        let operator = operator.expect("the operator's endpoint");
        let blobs = blob::Store::memory(&operator);
        let router = operator.router().accept(blob::ALPN, blobs.clone()).spawn();
        Locket {
            hosts,
            log: Log::new(operator.clone(), stores),
            store: Store::serve(&dir.path().join("operator.sock")),
            network,
            relay,
            root,
            operator,
            blobs,
            _router: router,
            dir,
        }
    }

    /// Returns the network every endpoint binds on.
    #[must_use]
    pub fn network(&self) -> &Loopback {
        &self.network
    }

    /// Returns the root seed.
    #[must_use]
    pub fn root(&self) -> &Seed<Root> {
        &self.root
    }

    /// Returns the log, as the operator reads and appends to it.
    #[must_use]
    pub fn log(&self) -> &Log {
        &self.log
    }

    /// Returns the operator's nix store, whose derivations [`Locket::submit`] submits.
    #[must_use]
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Returns the operator's endpoint.
    #[must_use]
    pub fn operator(&self) -> &Endpoint {
        &self.operator
    }

    /// Returns the configuration of a host's daemon whose system names `stores` the store hosts,
    /// the first leading, and opens the credentials of `units`.
    #[must_use]
    pub fn config(&self, stores: &[&str], units: &[&str]) -> Config {
        let mut config = Config::default();
        config.opened.stores = stores.iter().map(|host| self.hosts[*host].id).collect();
        config.opened.units = units.iter().map(|unit| name(unit)).collect();
        config
    }

    /// Has `host` boot the system of `config`, which its store holds.
    pub fn boot(&self, host: &str, config: Config) {
        let node = &self.hosts[host];
        let composed = Composed {
            host: host.to_owned(),
            config,
        };
        let path = node
            .store
            .add(&format!("system-{host}"), composed.text().as_bytes(), []);
        fs_err::write(node.dir.join("current"), path.to_string()).expect("the link");
    }

    /// Starts every node's daemon.
    pub async fn start(&self) {
        for node in self.hosts.values() {
            node.start().await;
        }
    }

    /// Returns the derivation that builds `composed`, held in the operator's store.
    #[must_use]
    pub fn derivation(&self, composed: &Composed) -> Derivation<StorePath> {
        let name = format!("system-{}", composed.host);
        self.store.derivation(&name, Ok(composed.text()))
    }

    /// Returns the closure of `derivation`'s `.drv` file in the operator's blob store, which
    /// the operator serves.
    async fn closure(&self, derivation: &Derivation<StorePath>) -> control::Closure {
        let mut daemon = Daemon::connect(self.store.socket())
            .await
            .expect("the store");
        let added = closure::add(&self.blobs, derivation.drv_path(), &mut daemon).await;
        let (closure, held) = added.expect("the closure");
        // The operator's store keeps what it adds until it drops.
        std::mem::forget(held);
        closure
    }

    /// Appends, as `deploy` does, the `Declaration` of every node, the system of each the
    /// configuration `configs` names for it, with `store` its store hosts and each of `units`, a
    /// host's unit by name, and then a job of each platform building the systems no run has
    /// built. Returns the declaration's offset.
    ///
    /// # Panics
    ///
    /// Panics if the declaration is refused or the log refuses an append.
    pub async fn deploy(
        &self,
        store: &[&str],
        units: &[(&str, &str)],
        configs: &BTreeMap<&str, Config>,
    ) -> Offset {
        let mut builds = BTreeMap::new();
        let mut jobs: BTreeMap<Nix, Vec<Target>> = BTreeMap::new();
        for (host, config) in configs {
            let node = &self.hosts[*host];
            let composed = Composed {
                host: (*host).to_owned(),
                config: config.clone(),
            };
            let derivation = self.derivation(&composed);
            let closure = self.closure(&derivation).await;
            let system = nix::test_utils::derivation(
                derivation.drv_path().clone(),
                derivation.out_path().clone(),
            );
            builds.insert(
                node.id,
                Build {
                    derivation: system,
                    closure,
                    platform: node.platform,
                },
            );
            let target = Target {
                derivation,
                closure,
            };
            jobs.entry(node.platform).or_default().push(target);
        }
        let hosts = self
            .hosts
            .iter()
            .map(|(host, node)| (name(host), node.id))
            .collect();
        let roles = Roles::new(store.iter().map(|host| name(host)).collect()).expect("the roles");
        let units = units
            .iter()
            .map(|(host, unit)| self.unit(host, unit, Grant::default()));
        let topology = Topology::new(hosts, roles, units.collect()).expect("a topology");
        let declaration = Declaration::new(topology, builds).expect("a declaration");
        let offset = self
            .append(&declaration.with_relay(self.relay.clone()))
            .await;
        for (platform, targets) in jobs {
            self.append(&Job::Submitted { platform, targets }).await;
        }
        offset
    }

    /// Returns the unit `unit` of `host`, granted `grant`.
    #[must_use]
    pub fn unit(&self, host: &str, unit: &str, grant: Grant) -> Unit {
        let names = Names {
            locket: name(Locket::NAME),
            host: name(host),
        };
        let credential = Credential::new(&self.root, names, &[], None).unit(&name(unit));
        Unit {
            host: self.hosts[host].id,
            name: name(unit),
            id: credential.seed().id(),
            grant,
        }
    }

    /// Submits a job of `platform` building each of `derivations`, held in the operator's store,
    /// and returns its offset.
    pub async fn submit(&self, platform: Nix, derivations: &[Derivation<StorePath>]) -> Offset {
        let mut targets = Vec::new();
        for derivation in derivations {
            let closure = self.closure(derivation).await;
            targets.push(Target {
                derivation: derivation.clone(),
                closure,
            });
        }
        self.append(&Job::Submitted { platform, targets }).await
    }

    /// Appends `payload` as the operator, and returns its offset.
    ///
    /// # Panics
    ///
    /// Panics if the log refuses it.
    pub async fn append(&self, payload: &impl Payload) -> Offset {
        let appended = self.log.writer().commit(Batch::new().put(payload)).await;
        appended.expect("the log takes the operator's record").start
    }

    /// Returns the records of `T`'s topic.
    ///
    /// # Panics
    ///
    /// Panics if the log refuses the fold.
    pub async fn records<T: Payload + Clone + Send + Sync + 'static>(&self) -> Vec<Record<T>> {
        let records = self.log.fold(Vec::<Record<T>>::push).await;
        records.expect("the records").borrow().clone()
    }

    /// Waits until the log's folds hold `holds`, which `what` names.
    ///
    /// # Panics
    ///
    /// Panics if they do not within [`WAIT`].
    pub async fn until(&self, what: &str, holds: impl FnMut(&Ref<'_>) -> bool) {
        let waited = async {
            let mut folds = Folds::fold(&self.log).await.expect("the folds");
            folds.wait_for(holds).await.expect("the folds");
        };
        tokio::time::timeout(WAIT, waited)
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
    }

    /// Waits until every host the newest `Declaration` names runs the system it names.
    pub async fn converged(&self) {
        self.until("the locket to converge", |folds| {
            let Some(newest) = folds.declaration() else {
                return false;
            };
            newest.payload.builds().iter().all(|(host, build)| {
                let running = folds.running(*host);
                running.is_some_and(|running| running.payload.system == build.system())
            })
        })
        .await;
    }

    /// Returns the locket's directory.
    #[must_use]
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }
}

impl Drop for Locket {
    /// Has every machine end at once, each daemon closing its endpoints alongside the others',
    /// before each [`Node`] is joined.
    fn drop(&mut self) {
        for node in self.hosts.values() {
            node.control.send_replace(Run::Gone);
        }
    }
}

/// Returns the name `text`.
fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

/// Waits until `holds`, which `what` names, checking it every few milliseconds.
///
/// # Panics
///
/// Panics if it does not hold within [`WAIT`].
pub async fn eventually(what: &str, mut holds: impl FnMut() -> bool) {
    let waited = async {
        while !holds() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(WAIT, waited)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

/// Returns once no handle holds the lock of `lock`, a store's file: the log's store and the blob
/// store close on threads of their own, which hold the lock after the daemon that dropped the
/// store has ended.
async fn released(lock: &Path) {
    let what = format!("`{}` to be released", lock.display());
    eventually(&what, || {
        std::fs::File::options()
            .read(true)
            .write(true)
            .open(lock)
            .map_or(true, |file| file.try_lock().is_ok())
    })
    .await;
}
