//! The locket in one process: `deploy`'s four steps against hosts that each run
//! [`daemon::test_utils::serve`], so the parts compose as they do on machines: the log, the blob
//! stores, the builder, converge and the switch. It runs on Linux and macOS alike.
//!
//! Hosts `a` (the log, an object store and the builder), `b` (no role) and `m` (darwin, so it
//! builds its own system, as a Mac does) are each a [`Node`]. A NixOS host starts on the image
//! [`build::boots_own_image`] gives it, `a` on its own system and `b` on the base system, which
//! names no host ([`base`]); `m` starts on the base system too, as a Mac's first `deploy` switches
//! it: a machine, its directory, a
//! [`Store`] served on a socket in it, and loopback ports of its own ([`Port`]), found through one
//! [`MemoryLookup`] with relays disabled. Each process of a machine is
//! [`daemon::test_utils::serve`] on a [`Machine`], on a thread and a runtime of its own, which end
//! with it as a process's tasks end with its exit; the machine starts it again when it stops, as
//! a service manager does. `deploy` runs on the test's runtime with a store of its own, evaluating
//! through [`Evaluation`].
//!
//! The fakes are at the boundaries alone. Evaluation writes each host's system as what it was
//! composed of ([`Composed`]), so a change to the declaration changes the system, and a host
//! listing the module `unbuildable` fails to build. A [`Store`] speaks nix's worker protocol and
//! builds a derivation into the file it names, so every closure is installed from another host's
//! blob store and built where it is built on machines. A machine's switch points its link at the
//! system, and starts the process again when the system's process configuration differs; a system
//! listing `broken` fails to switch, its failure inside `Ok`, as a Mac's does. Reconciles back
//! off from [`BACKOFF`], so a scenario takes a second or so.
//!
//! Each machine's events at `warn` and above that a host's process logs ([`EVENTS`]) are kept by
//! host, and each scenario names those it causes ([`Fixture::quiet`]).

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::hash::{BuildHasher as _, Hasher as _, RandomState};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use build::{Requirements, SecretRequirements};
use daemon::test_utils::{Bound, EVENTS, Platform, Reporter, serve};
use futures_util::{Stream, stream};
use identity::{Credential, Names};
use iroh::address_lookup::EndpointInfo;
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::{Builder, presets};
use iroh::{Endpoint, RelayMode};
use log::server::{Asked, Mode, Server};
use log::{Payload, Record};
use nix::test_utils::Store;
use protocol::fold::Ref;
use protocol::process::{Process, SecretName};
use protocol::{Counts, Progresses, Relay, Stage};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber, warn};
use tracing_subscriber::layer::{Context as Layered, SubscriberExt as _};
use tracing_subscriber::{EnvFilter, Layer};

use super::*;
use crate::reach::Reach;

/// The locket's name.
const CLUSTER: &str = "test";

/// The hosts, each with its platform.
const HOSTS: [(&str, &str); 3] = [
    ("a", "x86_64-linux"),
    ("b", "x86_64-linux"),
    ("m", "aarch64-darwin"),
];

/// The first wait after a failed reconcile.
const BACKOFF: Duration = Duration::from_millis(50);

/// The longest a scenario waits for the locket to reach a state.
const WAIT: Duration = Duration::from_secs(60);

/// The plaintext of the secret every host reads.
const TOKEN: &str = "a token";

/// The secret every host's user reads, the own secret of the module `base` every host lists,
/// held by its one part.
const TOKEN_SECRET: &str = "modules/base/base/secrets/token.secret";

/// The secret the user of a host listing the module `reader`, as `b` does, reads, that module's
/// own.
const GREETING: &str = "modules/reader/reader/secrets/greeting.secret";

/// What the evaluation writes a host's system as: the host, its modules, and what its process
/// reads, which a machine's switch compares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Composed {
    host: String,
    modules: Vec<String>,
    process: Process,
}

impl Composed {
    /// Returns what `host` of `declaration` is composed of: its process holds the secrets its
    /// users read, as `lib.compose` keeps those `locket.secrets` names ([`Composed::named`]) of
    /// the ones each user may read: `token` on every host and `greeting` on a host that lists the
    /// module `reader`.
    fn of(declaration: &declaration::Locket, host: &declaration::Host) -> Composed {
        let mut composed = Composed {
            host: host.name().to_string(),
            modules: host.modules().to_vec(),
            process: build::process(declaration, host),
        };
        let named = Composed::named();
        composed.process.secrets.users = host
            .secrets()
            .users
            .iter()
            .map(|(user, secrets)| {
                let mut secrets = secrets.clone();
                secrets.retain(|name, _| named.contains(name));
                (user.clone(), secrets)
            })
            .collect();
        composed
    }

    /// Returns the names `locket.secrets` gives every host's users.
    fn named() -> BTreeSet<SecretName> {
        ["token", "greeting"]
            .map(|name| name.parse().expect("a secret's name"))
            .into()
    }

    /// Returns the system at `system` in `store`.
    fn read(store: &Store, system: &System) -> Composed {
        let contents = store
            .contents(system.store_path())
            .expect("the system held");
        toml::from_str(std::str::from_utf8(&contents).expect("text")).expect("a composed system")
    }

    /// Returns whether the system imports the module `module`, through its one part.
    fn lists(&self, module: &str) -> bool {
        let part = format!("modules/{module}/{module}");
        self.modules.contains(&part)
    }

    /// Returns the derivation of the system in `store`: it builds a file holding `self`, unless
    /// it lists `unbuildable`.
    fn derivation(&self, store: &Store) -> Derivation<System> {
        let built = if self.lists("unbuildable") {
            Err("the module `unbuildable` fails to build".to_owned())
        } else {
            Ok(toml::to_string(self).expect("a composed system serialises"))
        };
        store.derivation(&format!("system-{}", self.host), built)
    }
}

/// The locket's evaluation as `deploy` runs it: each host's system, instantiated into the
/// store of the process that evaluates.
struct Evaluation<'a> {
    declaration: &'a declaration::Locket,
    store: &'a Store,
}

impl Evaluate for Evaluation<'_> {
    async fn system(&self, host: &declaration::Host) -> build::Result<Derivation<System>> {
        Ok(Composed::of(self.declaration, host).derivation(self.store))
    }

    async fn requirements(&self, host: &declaration::Host) -> build::Result<Requirements> {
        Ok(Requirements {
            secrets: SecretRequirements {
                opened: Composed::of(self.declaration, host).process.secrets,
                named: Composed::named(),
            },
            accounts: provision::Requirements::default(),
        })
    }

    async fn records(&self) -> build::Result<provision::dns::Records> {
        Ok(provision::dns::Records::new())
    }
}

/// What a machine's service manager wants of its process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Run {
    /// The process serves.
    Serving,
    /// The process stops and starts again, as after a switch that changed its configuration.
    Restart,
    /// The process stops, and the machine waits.
    Stopped,
    /// The process stops, and the machine ends.
    Gone,
}

/// A machine's process's platform: the machine's directory and state directory, its store, the
/// loopback addresses its endpoint and the log's bind, which stay the machine's across its
/// processes, the lookup that finds them and each endpoint the process bound, and its service
/// manager.
struct Machine {
    dir: PathBuf,
    state: PathBuf,
    store: Store,
    address: Arc<Port>,
    log: Arc<Port>,
    lookup: MemoryLookup,
    bound: Arc<Mutex<Vec<EndpointInfo>>>,
    control: Arc<watch::Sender<Run>>,
    pause: Arc<AtomicBool>,
}

impl Machine {
    /// Returns the system the machine runs, which its link `current` names.
    fn running(dir: &Path) -> System {
        let path = fs_err::read_to_string(dir.join("current")).expect("the running system");
        nix::test_utils::system(path.trim().parse().expect("a store path"))
    }
}

impl Platform for Machine {
    fn state(&self) -> &Path {
        &self.state
    }

    fn ready(&self) -> Result<()> {
        Ok(())
    }

    fn diagnostics(&self, _: &mut JoinSet<Result<Infallible>>, _: &Log, _: &Folds) {}

    /// Appends the `Status` of the system the machine runs, as a Mac's does.
    async fn report(&self, reporter: &mut Reporter<'_>) -> Result<System> {
        let running = Machine::running(&self.dir);
        reporter
            .append(&protocol::Status::new(running.clone(), Ok(())))
            .await?;
        Ok(running)
    }

    /// Points the machine's link at `system`, and has the service manager start the process
    /// again when the system's process differs from the running one's, or stop it once when the
    /// test paused the machine's next restart; a system that lists `broken` fails to switch.
    async fn switch(&self, system: &System, _: &mut Reporter<'_>) -> Result<Result<(), String>> {
        let target = Composed::read(&self.store, system);
        if target.lists("broken") {
            return Ok(Err(format!(
                "switch-to-configuration of `{system}` failed: the module `broken`"
            )));
        }
        let running = Composed::read(&self.store, &Machine::running(&self.dir));
        fs_err::write(self.dir.join("current"), system.to_string())?;
        if running.process != target.process {
            let paused = self.pause.swap(false, Ordering::SeqCst);
            self.control
                .send_replace(if paused { Run::Stopped } else { Run::Restart });
        }
        Ok(Ok(()))
    }

    /// Binds the host's endpoint and the log's each on its loopback address of the machine,
    /// again while another socket holds it for a moment, as a probe of another test's does.
    async fn bind(
        &self,
        bound: Bound,
        _: Relay,
        configure: impl Fn(Builder) -> Builder + Send,
    ) -> Result<Endpoint> {
        let address = match bound {
            Bound::Host => self.address.release(),
            Bound::Log => self.log.release(),
        };
        let mut attempts = 0;
        let endpoint = loop {
            match configure(loopback(&self.lookup, address)).bind().await {
                Ok(endpoint) => break endpoint,
                Err(_) if attempts < 100 => {
                    attempts += 1;
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(error) => return Err(error.into()),
            }
        };
        let found = EndpointInfo::from(endpoint.addr());
        self.lookup.set_endpoint_info(found.clone());
        lock(&self.bound).push(found);
        Ok(endpoint)
    }

    fn store(&self) -> &Path {
        self.store.socket()
    }

    fn backoff(&self) -> Duration {
        BACKOFF
    }

    fn stop(&self) -> Result<impl Future<Output = ()> + Send + 'static> {
        let mut runs = self.control.subscribe();
        Ok(async move {
            runs.wait_for(|run| *run != Run::Serving).await.ok();
        })
    }

    fn reloads(&self) -> Result<impl Stream<Item = ()> + Send + Unpin + 'static> {
        Ok(stream::pending())
    }
}

/// Returns the builder of an endpoint on `address`, on loopback alone with relays disabled,
/// finding others through `lookup`.
fn loopback(lookup: &MemoryLookup, address: SocketAddr) -> Builder {
    Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr(address)
        .expect("a loopback address")
        .address_lookup(lookup.clone())
}

/// Locks `mutex`, whatever a thread that panicked holding it left.
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A loopback address a machine keeps for one of its endpoints, as a machine keeps its ports:
/// a socket holds it while no endpoint does, so no other test binds it.
#[derive(Debug)]
struct Port {
    address: SocketAddr,
    held: Mutex<Option<UdpSocket>>,
}

impl Port {
    /// Returns a free loopback address, held, its port drawn below the ports Linux and macOS
    /// give a socket that names none, so no endpoint bound on any port takes it while its
    /// endpoint is down.
    fn new() -> Port {
        loop {
            let drawn = RandomState::new().build_hasher().finish() % 12_000;
            let port = 20_000 + u16::try_from(drawn).expect("below 12000");
            if let Ok(socket) = UdpSocket::bind((Ipv4Addr::LOCALHOST, port)) {
                return Port {
                    address: socket.local_addr().expect("its address"),
                    held: Mutex::new(Some(socket)),
                };
            }
        }
    }

    /// Releases the address to the endpoint about to bind it, and returns it.
    fn release(&self) -> SocketAddr {
        lock(&self.held).take();
        self.address
    }

    /// Holds the address again once its endpoint has closed.
    async fn hold(&self) {
        if lock(&self.held).is_some() {
            return;
        }
        let mut socket = None;
        eventually("the machine's port to be free", || {
            socket = UdpSocket::bind(self.address).ok();
            socket.is_some()
        })
        .await;
        *lock(&self.held) = socket;
    }
}

/// The events at `warn` and above, each as its target and fields.
#[derive(Debug, Clone, Default)]
struct Warnings(Arc<Mutex<Vec<String>>>);

impl Warnings {
    fn taken(&self) -> Vec<String> {
        std::mem::take(&mut *lock(&self.0))
    }
}

impl<S: Subscriber> Layer<S> for Warnings {
    fn on_event(&self, event: &Event<'_>, _: Layered<'_, S>) {
        if *event.metadata().level() > Level::WARN {
            return;
        }
        struct Fields(String);
        impl Visit for Fields {
            fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                self.0.push_str(&format!(" {}={value:?}", field.name()));
            }
        }
        let mut fields = Fields(event.metadata().target().to_owned());
        event.record(&mut fields);
        let mut held = lock(&self.0);
        held.push(fields.0);
    }
}

/// The message of the event a machine's process crashes at, once, while the test has set one.
#[derive(Debug, Clone, Default)]
struct Crash(Arc<Mutex<Option<&'static str>>>);

impl<S: Subscriber> Layer<S> for Crash {
    /// Panics at the event whose message is the one set, which unwinds the process's thread as a
    /// kill ends a process.
    fn on_event(&self, event: &Event<'_>, _: Layered<'_, S>) {
        struct Message(String);
        impl Visit for Message {
            fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        let mut message = Message(String::new());
        event.record(&mut message);
        let mut armed = lock(&self.0);
        if armed.is_some_and(|crash| message.0 == crash) {
            armed.take();
            drop(armed);
            panic!("the process crashes at `{}`", message.0);
        }
    }
}

/// Returns the subscriber of a thread: its events at `warn` and above into `warnings`, and to
/// standard error those `RUST_LOG` names, each under the thread's name; a process's thread
/// crashes at the event `crash` names.
fn subscriber(warnings: &Warnings, crash: Option<&Crash>) -> impl Subscriber + Send + Sync {
    let printed = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_thread_names(true)
        .with_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("off")));
    tracing_subscriber::registry()
        .with(warnings.clone().with_filter(EnvFilter::new(EVENTS)))
        .with(crash.cloned())
        .with(printed)
}

/// A node, one machine: its thread, its directory, its store, its service manager, whether its
/// next restart waits for the test, the event its process crashes at, whether its process serves,
/// and its warnings.
struct Node {
    id: Id<Host>,
    dir: PathBuf,
    store: Store,
    control: Arc<watch::Sender<Run>>,
    pause: Arc<AtomicBool>,
    crash: Crash,
    up: watch::Receiver<Up>,
    warnings: Warnings,
    thread: Option<JoinHandle<()>>,
}

/// Whether a machine's process serves, and how many times it has started.
#[derive(Debug, Clone, Copy, Default)]
struct Up {
    serving: bool,
    starts: u64,
}

/// What a machine's process runs as.
struct Identity {
    root: PathBuf,
    names: Names,
}

impl Node {
    /// Starts the machine of the host `identity` names in `dir`, stopped, on a thread named for
    /// it; its endpoint binds a loopback address of its own, which `lookup` finds.
    fn spawn(identity: Identity, id: Id<Host>, dir: &Path, lookup: &MemoryLookup) -> Node {
        fs_err::create_dir_all(dir.join("state")).expect("the state directory");
        let (control, _) = watch::channel(Run::Stopped);
        let control = Arc::new(control);
        let (serving, up) = watch::channel(Up::default());
        let (stored, store) = std::sync::mpsc::channel();
        let warnings = Warnings::default();
        let pause = Arc::new(AtomicBool::new(false));
        let crash = Crash::default();
        let name = identity.names.host.to_string();
        let machine = {
            let (dir, control, warnings) = (dir.to_owned(), Arc::clone(&control), warnings.clone());
            let (lookup, pause, crash) = (lookup.clone(), Arc::clone(&pause), crash.clone());
            move || {
                let _default = tracing::subscriber::set_default(subscriber(&warnings, None));
                let machine = run(
                    identity, dir, lookup, control, pause, crash, serving, stored, warnings,
                );
                runtime().block_on(machine);
            }
        };
        let thread = std::thread::Builder::new()
            .name(name)
            .spawn(machine)
            .expect("the machine's thread");
        Node {
            id,
            dir: dir.to_owned(),
            store: store.recv().expect("the machine's store"),
            control,
            pause,
            crash,
            up,
            warnings,
            thread: Some(thread),
        }
    }

    /// Starts the process, and returns once it serves.
    async fn start(&self) {
        self.control.send_replace(Run::Serving);
        self.up
            .clone()
            .wait_for(|up| up.serving)
            .await
            .expect("the machine");
    }

    /// Stops the process, and returns once it has stopped.
    async fn stop(&self) {
        self.control.send_replace(Run::Stopped);
        self.up
            .clone()
            .wait_for(|up| !up.serving)
            .await
            .expect("the machine");
    }

    /// Has the machine's next switch that starts the process again stop it instead, and wait
    /// for the test to start it.
    fn pause_next_restart(&self) {
        self.pause.store(true, Ordering::SeqCst);
    }

    /// Has the process crash at the next event whose message is `message`, as a process killed
    /// at that point of its work.
    fn crash_at(&self, message: &'static str) {
        *lock(&self.crash.0) = Some(message);
    }

    /// Returns whether the process crashed at the event [`Node::crash_at`] named.
    fn crashed(&self) -> bool {
        lock(&self.crash.0).is_none()
    }

    /// Returns whether the process serves.
    fn serving(&self) -> bool {
        self.up.borrow().serving
    }

    /// Returns the system the machine runs.
    fn running(&self) -> System {
        Machine::running(&self.dir)
    }

    /// Returns the plaintext of this process's user's secret `name` opened, `None` while none
    /// is.
    fn opened(&self, name: &str) -> Option<String> {
        let user = uzers::get_current_username().expect("this process's user");
        std::fs::read_to_string(self.dir.join("secrets").join(user).join(name)).ok()
    }

    /// Returns how many times the process has started.
    fn starts(&self) -> u64 {
        self.up.borrow().starts
    }

    /// Returns the names of the builder's out-links in the state directory.
    fn links(&self) -> BTreeSet<String> {
        let systems = self.dir.join("state/builder/systems");
        let entries = std::fs::read_dir(systems).into_iter().flatten();
        let names = entries.map(|entry| entry.expect("an entry").file_name());
        names
            .map(|name| name.to_string_lossy().into_owned())
            .collect()
    }

    /// Stops the process, empties its state directory of all but the log and the blob store,
    /// and starts it again.
    async fn wipe(&self) {
        self.stop().await;
        for entry in fs_err::read_dir(self.dir.join("state")).expect("the state directory") {
            let path = entry.expect("an entry").path();
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
            if !matches!(name.as_deref(), Some("log" | "blobs")) {
                fs_err::remove_dir_all(&path)
                    .or_else(|_| fs_err::remove_file(&path))
                    .expect("emptied");
            }
        }
        self.start().await;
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

impl Drop for Fixture {
    /// Has every machine end at once, each process closing its endpoints alongside the others',
    /// before each [`Node`] is joined.
    fn drop(&mut self) {
        for host in self.hosts.values() {
            host.control.send_replace(Run::Gone);
        }
    }
}

/// Returns a runtime on the current thread.
fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
}

/// Runs a machine: serves its store, sends it on `stored`, then runs its process each time
/// `control` asks, on a thread and a runtime of its own, its warnings into `warnings`, crashing
/// at the event `crash` names, its next restart paused while `pause` holds, telling `serving`
/// whether it serves, until `control` says the machine is gone. A process that fails or crashes
/// starts again after [`BACKOFF`], and one that exits starts again at once, as systemd's
/// `Restart=always` does.
#[expect(clippy::too_many_arguments, reason = "a machine's parts, each its own")]
async fn run(
    identity: Identity,
    dir: PathBuf,
    lookup: MemoryLookup,
    control: Arc<watch::Sender<Run>>,
    pause: Arc<AtomicBool>,
    crash: Crash,
    serving: watch::Sender<Up>,
    stored: std::sync::mpsc::Sender<Store>,
    warnings: Warnings,
) {
    let store = Store::serve(&dir.join("nix.sock"));
    stored.send(store.clone()).expect("the test");
    let (address, log) = (Arc::new(Port::new()), Arc::new(Port::new()));
    let mut runs = control.subscribe();
    loop {
        let run = runs
            .wait_for(|run| matches!(run, Run::Serving | Run::Restart | Run::Gone))
            .await
            .map(|run| *run)
            .unwrap_or(Run::Gone);
        if run == Run::Gone {
            return;
        }
        control.send_replace(Run::Serving);
        let config = dir.join("config.toml");
        let running = Composed::read(&store, &Machine::running(&dir));
        let process = toml::to_string(&running.process).expect("a process serialises");
        fs_err::write(&config, process).expect("the process configuration");
        let root = Seed::read(&identity.root).expect("the root seed");
        let credential = Credential::new(&root, identity.names.clone(), None);
        let bound = Arc::new(Mutex::new(Vec::new()));
        let machine = Machine {
            dir: dir.clone(),
            state: dir.join("state"),
            store: store.clone(),
            address: Arc::clone(&address),
            log: Arc::clone(&log),
            lookup: lookup.clone(),
            bound: Arc::clone(&bound),
            control: Arc::clone(&control),
            pause: Arc::clone(&pause),
        };
        serving.send_modify(|up| {
            up.serving = true;
            up.starts += 1;
        });
        let (ended, exited) = oneshot::channel();
        let secrets = dir.join("secrets");
        let process = {
            let (warnings, crash) = (warnings.clone(), crash.clone());
            move || {
                let _default =
                    tracing::subscriber::set_default(subscriber(&warnings, Some(&crash)));
                let runtime = runtime();
                let served = runtime.block_on(serve(machine, credential, &config, Some(&secrets)));
                // Every task the process spawned ends with its runtime, as with its exit.
                drop(runtime);
                ended.send(served).ok();
            }
        };
        std::thread::Builder::new()
            .name(identity.names.host.to_string())
            .spawn(process)
            .expect("the process's thread");
        let served = exited
            .await
            .unwrap_or_else(|_| Err(anyhow!("the process crashed")));
        address.hold().await;
        log.hold().await;
        released(&dir.join("state/log/lock")).await;
        released(&dir.join("state/blobs/blobs.db")).await;
        // Each endpoint the process bound is found no more, unless another process bound its
        // key since, as the log's when the log moved.
        for found in lock(&bound).drain(..) {
            if lookup.get_endpoint_info(found.endpoint_id).as_ref() == Some(&found) {
                lookup.remove_endpoint_info(found.endpoint_id);
            }
        }
        serving.send_modify(|up| up.serving = false);
        if let Err(error) = served {
            warn!(error = %format_args!("{error:#}"), "the process failed");
            tokio::time::sleep(BACKOFF).await;
        }
    }
}

/// How an `deploy` ended: each host's change as planned, and its exit code.
#[derive(Debug)]
struct Deployed {
    changes: BTreeMap<String, Change>,
    code: ExitCode,
}

impl Deployed {
    /// Returns the hosts planned as `change`.
    fn planned(&self, change: Change) -> BTreeSet<&str> {
        self.changes
            .iter()
            .filter(|(_, planned)| **planned == change)
            .map(|(host, _)| host.as_str())
            .collect()
    }
}

/// A locket in one process: its directory, which holds the declaration and each machine, the
/// root seed's file, the lookup every endpoint is found through, the machines, the store `deploy`
/// evaluates into, the modules each host lists beside `base`, the user every host
/// carries, an admitted client of the locket that reads the log, and `deploy`'s warnings.
struct Fixture {
    hosts: BTreeMap<String, Node>,
    reader: Reach,
    store: Store,
    lookup: MemoryLookup,
    log: String,
    modules: BTreeMap<String, Vec<String>>,
    user: String,
    warnings: Warnings,
    root: PathBuf,
    dir: tempfile::TempDir,
}

impl Fixture {
    /// Writes the declaration under a root seed of its own, starts the machines, `a` on its own
    /// system as `locket build image a` writes it and `b` and `m` on a base system, and starts each
    /// process.
    async fn new(warnings: &Warnings) -> Fixture {
        let dir = tempfile::tempdir().expect("a directory");
        let root = dir.path().join("root.seed");
        fs_err::write(&root, hex::encode([7; 32])).expect("the root seed");
        let user = uzers::get_current_username()
            .expect("this process's user")
            .to_string_lossy()
            .into_owned();
        let declaration = dir.path().join("declaration");
        for module in ["base", "reader", "extra", "broken", "unbuildable"] {
            let part = declaration.join("modules").join(module).join(module);
            fs_err::create_dir_all(&part).expect("a module");
            fs_err::write(part.join("default.nix"), "{ nixos = { }; darwin = { }; }\n")
                .expect("a module");
        }
        let users = declaration.join("users").join(&user);
        fs_err::create_dir_all(&users).expect("a user");
        fs_err::write(
            users.join("default.nix"),
            "{ nixos = { }; darwin = { }; }\n",
        )
        .expect("a user");
        let lookup = MemoryLookup::new();
        let store = Store::serve(&dir.path().join("nix.sock"));
        let seed = Seed::read(&root).expect("the root seed");
        seal(&declaration, &seed, TOKEN_SECRET, TOKEN);
        seal(&declaration, &seed, GREETING, "first");
        let mut modules: BTreeMap<String, Vec<String>> = HOSTS
            .iter()
            .map(|(host, _)| ((*host).to_owned(), Vec::new()))
            .collect();
        modules.insert("b".to_owned(), vec!["reader".to_owned()]);
        write(&declaration, "a", &modules, &user);
        let opened = open(&declaration, &seed);
        let membership = opened.membership();
        let endpoint = loopback(&lookup, (Ipv4Addr::LOCALHOST, 0).into());
        let reader = Reach::new(&membership, &seed, [], endpoint)
            .await
            .expect("the reader");
        lookup.set_endpoint_info(reader.endpoint().addr());
        let mut fixture = Fixture {
            dir,
            root,
            lookup,
            hosts: BTreeMap::new(),
            store,
            log: "a".to_owned(),
            modules,
            user,
            reader,
            warnings: warnings.clone(),
        };
        let declaration = opened;
        for (name, _) in HOSTS {
            let names = Names {
                locket: CLUSTER.parse().expect("a name"),
                host: name.parse().expect("a name"),
            };
            let id = declaration.topology().hosts()[&names.host];
            let identity = Identity {
                root: fixture.root.clone(),
                names,
            };
            let host_dir = fixture.dir.path().join("hosts").join(name);
            let host = Node::spawn(identity, id, &host_dir, &fixture.lookup);
            let declared = declaration
                .host(&name.parse().expect("a name"))
                .expect("a host");
            let own =
                declared.class() == Class::Nixos && build::boots_own_image(&declaration, declared);
            let system = if own {
                let derivation = Composed::of(&declaration, declared).derivation(&host.store);
                let mut daemon = Daemon::connect(host.store.socket())
                    .await
                    .expect("a's store");
                derivation
                    .build(&mut daemon, &host_dir.join("image"), |_| {})
                    .await
                    .expect("a's own system")
            } else {
                base(&host.store)
            };
            fs_err::write(host_dir.join("current"), system.to_string()).expect("the link");
            fixture.hosts.insert(name.to_owned(), host);
        }
        for host in fixture.hosts.values_mut() {
            host.start().await;
        }
        fixture
    }

    /// Returns the root seed.
    fn root(&self) -> Seed<Root> {
        Seed::read(&self.root).expect("the root seed")
    }

    /// Returns the declaration's directory.
    fn declared(&self) -> PathBuf {
        self.dir.path().join("declaration")
    }

    /// Seals `plaintext` as the secret `path` of the declaration.
    fn seal(&self, path: &str, plaintext: &str) {
        seal(&self.declared(), &self.root(), path, plaintext);
    }

    /// Declares `modules` for `host`, beside `base`, and writes the locket's file.
    fn declare(&mut self, host: &str, modules: &[&str]) {
        let modules = modules.iter().map(|module| (*module).to_owned()).collect();
        self.modules.insert(host.to_owned(), modules);
        write(&self.declared(), &self.log, &self.modules, &self.user);
    }

    /// Declares `host` the log's host, and writes the locket's file.
    fn move_log(&mut self, host: &str) {
        host.clone_into(&mut self.log);
        write(&self.declared(), &self.log, &self.modules, &self.user);
    }

    /// Opens the declaration.
    fn declaration(&self) -> declaration::Locket {
        open(&self.declared(), &self.root())
    }

    /// Returns host `name`.
    fn host(&mut self, name: &str) -> &mut Node {
        self.hosts.get_mut(name).expect("a host")
    }

    /// Runs `deploy` on the declaration, its four steps in order, its follow ended by
    /// `interrupt`; returns each host's change and the exit code.
    async fn deploy_until(&self, interrupt: impl Future<Output = std::io::Result<()>>) -> Deployed {
        let declaration = self.declaration();
        let root = self.root();
        let endpoint = loopback(&self.lookup, (Ipv4Addr::LOCALHOST, 0).into());
        let reach = Reach::declared(&declaration, &root, endpoint)
            .await
            .expect("the locket's reach");
        self.lookup.set_endpoint_info(reach.endpoint().addr());
        let deployed = reach.close_after(async {
            let mut daemon = Daemon::connect(self.store.socket())
                .await
                .expect("the store");
            let credentials = Credentials::held(&declaration, &root);
            let evaluation = Evaluation {
                declaration: &declaration,
                store: &self.store,
            };
            let layout = Layout::default();
            let live = Live::new(&layout);
            let (plan, context) = Context::new(
                &declaration,
                &reach,
                &evaluation,
                None,
                &credentials,
                oneshot::channel().0,
                std::future::ready(BTreeSet::new()),
                &mut daemon,
                &layout,
                &live,
            )
            .await
            .expect("the plan");
            let newest = plan.against.newest().map(|newest| &newest.payload);
            let changes = plan
                .record
                .plan(newest)
                .into_iter()
                .map(|(host, _, change, _)| (host.to_string(), change))
                .collect();
            let created = plan
                .create(context, &layout, &live)
                .await
                .expect("the machines");
            let (code, _) = created
                .publish(&layout, &live, interrupt, &BTreeSet::new())
                .await
                .expect("the publish");
            Deployed { changes, code }
        });
        let deployed = deployed.await;
        reach.endpoint().close().await;
        deployed
    }

    /// Runs `deploy` to its end.
    async fn deploy(&self) -> Deployed {
        self.deploy_until(std::future::pending()).await
    }

    /// Plans the declaration, as `diff` does, and returns each host's change, or the refusal.
    async fn plan(&self) -> Result<BTreeMap<String, Change>> {
        self.planned(&[]).await.map(|(changes, _)| changes)
    }

    /// Plans the declaration, as `diff` does with the accounts section creating the cloud hosts
    /// `created`, and returns each host's change and the hosts whose credential it checked, or
    /// the refusal.
    async fn planned(
        &self,
        created: &[&str],
    ) -> Result<(BTreeMap<String, Change>, BTreeSet<String>)> {
        let created: BTreeSet<Name> = created
            .iter()
            .map(|host| host.parse().expect("a name"))
            .collect();
        let declaration = self.declaration();
        let root = self.root();
        let endpoint = loopback(&self.lookup, (Ipv4Addr::LOCALHOST, 0).into());
        let reach = Reach::declared(&declaration, &root, endpoint)
            .await
            .expect("the locket's reach");
        let planned = reach.close_after(async {
            let mut daemon = Daemon::connect(self.store.socket())
                .await
                .expect("the store");
            let credentials = Credentials::held(&declaration, &root);
            let evaluation = Evaluation {
                declaration: &declaration,
                store: &self.store,
            };
            let layout = Layout::default();
            let live = Live::new(&layout);
            let (plan, _) = Context::new(
                &declaration,
                &reach,
                &evaluation,
                None,
                &credentials,
                oneshot::channel().0,
                std::future::ready(created),
                &mut daemon,
                &layout,
                &live,
            )
            .await?;
            let newest = plan.against.newest().map(|newest| &newest.payload);
            let changes = plan.record.plan(newest).into_iter();
            let changes = changes
                .map(|(host, _, change, _)| (host.to_string(), change))
                .collect();
            let checked = plan.credentials.keys().map(Name::to_string).collect();
            Ok((changes, checked))
        });
        let planned = planned.await;
        // `close_after` bounds the close by `DRAIN`; the test waits for it, so the endpoint
        // drops closed however long a loaded machine takes.
        reach.endpoint().close().await;
        planned
    }

    /// Returns the records of `T`'s topic.
    async fn records<T: Payload + Clone + Send + Sync + 'static>(&self) -> Vec<Record<T>> {
        let (log, _) = self.reader.log();
        let records = log.fold(Vec::<Record<T>>::push).await.expect("the records");
        records.borrow().clone()
    }

    /// Returns the log's folds.
    async fn folds(&self) -> Folds {
        let (log, _) = self.reader.log();
        Folds::fold(&log).await.expect("the folds")
    }

    /// Waits until the log's folds hold `holds`, which `what` names.
    async fn until(&self, what: &str, holds: impl FnMut(&Ref<'_>) -> bool) {
        let mut folds = self.folds().await;
        tokio::time::timeout(WAIT, folds.wait_for(holds))
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
            .expect("the folds");
    }

    /// Waits until the log's folds and its `progress` fold hold `holds`, which `what` names.
    async fn progressed(&self, what: &str, mut holds: impl FnMut(&Ref<'_>, &Progresses) -> bool) {
        let mut folds = self.folds().await;
        let (log, _) = self.reader.log();
        let mut progresses = log.fold(Progresses::insert).await.expect("the fold");
        let waited = async {
            while !holds(&folds.borrow(), &progresses.borrow_and_update()) {
                tokio::select! {
                    changed = folds.changed() => changed.expect("the folds"),
                    changed = progresses.changed() => changed.expect("the fold"),
                }
            }
        };
        tokio::time::timeout(WAIT, waited)
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
    }

    /// Waits until every host the newest `Declaration` names runs the system it names, and
    /// opens the secret every host reads.
    async fn converged(&self) {
        self.until("the locket to converge", |folds| {
            let Some(newest) = folds.declaration() else {
                return false;
            };
            newest.payload.builds().iter().all(|(host, build)| {
                folds
                    .running(*host)
                    .is_some_and(|running| running.payload.system == build.system())
            })
        })
        .await;
        eventually("each host to open its secret", || {
            let token = |host: &Node| host.opened("token");
            self.hosts
                .values()
                .all(|host| token(host).as_deref() == Some(TOKEN))
        })
        .await;
    }

    /// Returns the system the newest `Declaration` names for `host`.
    async fn declared_system(&self, host: &str) -> System {
        let declarations = self.records::<Declaration>().await;
        let newest = declarations.last().expect("a declaration");
        newest.payload.builds()[&self.hosts[host].id].system()
    }

    /// Returns the composition of the system `host` runs.
    fn running(&self, host: &str) -> Composed {
        let host = &self.hosts[host];
        Composed::read(&host.store, &host.running())
    }

    /// Returns the `Status`es `host` appended.
    async fn statuses(&self, host: &str) -> Vec<protocol::Status> {
        let id = self.hosts[host].id;
        let records = self.records::<protocol::Status>().await;
        records
            .into_iter()
            .filter(|record| record.author == EndpointId::from(id))
            .map(|record| record.payload)
            .collect()
    }

    /// Returns each `Progress` of `host`'s way to the system the newest `Declaration` names for it,
    /// in the log's order, once `holds` of them, which `what` names.
    async fn progress(
        &self,
        host: &str,
        what: &str,
        holds: impl Fn(&[Record<protocol::Progress>]) -> bool,
    ) -> Vec<Record<protocol::Progress>> {
        let id = self.hosts[host].id;
        let newest = self.records::<Declaration>().await;
        let newest = newest.last().expect("a declaration").offset;
        let waited = async {
            loop {
                let records = self.records::<protocol::Progress>().await;
                let progress: Vec<_> = records
                    .into_iter()
                    .filter(|record| {
                        record.payload.host == id && record.payload.declaration == newest
                    })
                    .collect();
                if holds(&progress) {
                    return progress;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(WAIT, waited)
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
    }

    /// Waits until the furthest `Progress` of `host`'s way to its declared system stopped at
    /// `stage` ([`Ref::progress`]).
    async fn stopped(&self, host: &str, stage: Stage) {
        let id = self.hosts[host].id;
        let what = format!("{host}'s progress to stop at {stage}");
        self.progressed(&what, |folds, progresses| {
            let progress = folds.progress(progresses, id);
            progress.is_some_and(|progress| progress.payload.stage == stage)
        })
        .await;
    }

    /// Takes every warning each host and `deploy` logged, and requires each to be one of
    /// `expected`: a host's name and a part of the warning.
    fn quiet(&self, expected: &[(&str, &str)]) {
        let mut loud = Vec::new();
        let logged = self
            .hosts
            .iter()
            .map(|(name, host)| (name.as_str(), host.warnings.taken()))
            .chain([("deploy", self.warnings.taken())]);
        for (name, warnings) in logged {
            for warning in warnings {
                let caused = expected
                    .iter()
                    .any(|(host, part)| *host == name && warning.contains(part));
                if !caused {
                    loud.push(format!("{name}: {warning}"));
                }
            }
        }
        assert!(loud.is_empty(), "unexpected warnings:\n{}", loud.join("\n"));
    }
}

/// Returns the base system in `store`: composed of no host, no module and the default process, so
/// one system whatever host boots it.
fn base(store: &Store) -> System {
    let base = Composed {
        host: String::new(),
        modules: Vec::new(),
        process: Process::default(),
    };
    let text = toml::to_string(&base).expect("a composed system serialises");
    nix::test_utils::system(store.add("system-base", text.as_bytes(), []))
}

/// Seals `plaintext` under `root` as the secret `path` of the declaration in `declared`.
fn seal(declared: &Path, root: &Seed<Root>, path: &str, plaintext: &str) {
    let secret: Secret = path.parse().expect("a secret");
    secret
        .write(root, declared, plaintext.as_bytes())
        .expect("the secret sealed");
}

/// Writes the locket's file into the declaration in `declared`: `a` and `b` hold the store,
/// `log` named first so it holds the log, `a` builds, and every host carries `user` and lists
/// `base` and `modules`'.
fn write(declared: &Path, log: &str, modules: &BTreeMap<String, Vec<String>>, user: &str) {
    let other = if log == "a" { "b" } else { "a" };
    let store = format!("\"{log}\", \"{other}\"");
    let mut file = format!(
        "[locket]\n\
         nixpkgs = \"github:NixOS/nixpkgs/nixos-unstable\"\n\
         nix-darwin = \"github:nix-darwin/nix-darwin\"\n\
         state-version = {{ nixos = \"26.11\", darwin = 6 }}\n\n\
         [roles]\nstore = [{store}]\nbuilder = [\"a\"]\n",
    );
    for (name, system) in HOSTS {
        let modules: Vec<String> = std::iter::once("base")
            .chain(modules[name].iter().map(String::as_str))
            .map(|module| format!("\"{module}\""))
            .collect();
        file.push_str(&format!(
            "\n[hosts.{name}]\nsystem = \"{system}\"\nmodules = [{}]\nusers = [\"{user}\"]\n",
            modules.join(", "),
        ));
    }
    let clusters = declared.join("chain");
    fs_err::create_dir_all(&clusters).expect("the clusters");
    fs_err::write(clusters.join(format!("{CLUSTER}.toml")), file).expect("the locket");
}

/// Opens the declaration in `declared` under `root`.
fn open(declared: &Path, root: &Seed<Root>) -> declaration::Locket {
    let path = declared.join("chain").join(format!("{CLUSTER}.toml"));
    settings::open(&path, root).expect("the declaration")
}

/// Runs `scenario` on a fixture, `deploy`'s warnings and the test's own kept.
async fn scenario<F: Future<Output = ()>>(scenario: impl FnOnce(Fixture) -> F) {
    let warnings = Warnings::default();
    let _default = tracing::subscriber::set_default(subscriber(&warnings, None));
    let fixture = Fixture::new(&warnings).await;
    scenario(fixture).await;
}

/// Waits until `holds`, which `what` names, checking it every few milliseconds.
async fn eventually(what: &str, mut holds: impl FnMut() -> bool) {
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
/// store close on threads of their own, which hold the lock after the process that dropped the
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

/// Lets the locket run for twenty reconciles' first waits, the time in which a decision that
/// the log should not change would have changed it.
async fn settle() {
    tokio::time::sleep(BACKOFF * 20).await;
}

/// Returns the `Status`es of `statuses` that failed to switch to `system`.
fn failed(statuses: &[protocol::Status], system: &System) -> usize {
    statuses
        .iter()
        .filter(|status| status.system == *system && status.result.is_err())
        .count()
}

// Against an empty log every host plans new, and `deploy` appends one `Declaration`, waits for an
// object host to hold every closure, and exits 0, leaving `m`, a Mac whose process has yet to
// report. A second plan is unchanged for every host and appends nothing.
#[tokio::test]
async fn publish() {
    scenario(|fixture| async move {
        let deployed = fixture.deploy().await;
        assert_eq!(deployed.code, ExitCode::SUCCESS);
        assert_eq!(
            deployed.planned(Change::New),
            BTreeSet::from(["a", "b", "m"])
        );
        assert_eq!(fixture.records::<Declaration>().await.len(), 1);
        fixture.converged().await;
        let planned = fixture.plan().await.expect("the plan");
        assert!(
            planned.values().all(|change| *change == Change::Unchanged),
            "{planned:?}"
        );
        assert_eq!(fixture.records::<Declaration>().await.len(), 1);
        fixture.quiet(&[]);
    })
    .await;
}

// The bootstrap host, `a`, which holds the log and builds its own system, boots its own image;
// `b`, which `a` builds, boots the base system, the same whichever host boots it, and runs before
// any `Declaration` names it. Once `deploy` appends one, `b` is admitted, installs the system `a`
// builds for it, switches from the base system as from any other and reports it, building
// nothing itself.
#[tokio::test]
async fn created_from_the_base_image() {
    scenario(|fixture| async move {
        let a = &fixture.hosts["a"];
        assert_eq!(fixture.running("a").host, "a", "a's own system");
        let b = &fixture.hosts["b"];
        assert_eq!(b.running(), base(&b.store));
        assert_eq!(
            b.running(),
            base(&a.store),
            "one base system for every host"
        );
        assert!(fixture.records::<Declaration>().await.is_empty());
        let deployed = fixture.deploy().await;
        assert_eq!(deployed.code, ExitCode::SUCCESS);
        fixture.converged().await;
        let declared = fixture.declared_system("b").await;
        assert_eq!(fixture.hosts["b"].running(), declared);
        assert!(fixture.hosts["b"].store.built().is_empty());
        let reported = fixture.statuses("b").await;
        assert!(reported.iter().any(|status| status.system == declared));
        fixture.quiet(&[]);
    })
    .await;
}

// A store host the accounts section restarted is asked again until it answers: with every store
// host down, `reachable` refuses at once when none was restarted, and returns the hosts once they
// are up when they were.
#[tokio::test]
async fn a_restarted_store_host_is_waited_for() {
    scenario(|fixture| async move {
        let declaration = fixture.declaration();
        let root = fixture.root();
        let endpoint = loopback(&fixture.lookup, (Ipv4Addr::LOCALHOST, 0).into());
        let reach = Reach::declared(&declaration, &root, endpoint)
            .await
            .expect("the locket's reach");
        let stores: BTreeSet<Name> = declaration.topology().roles().store().cloned().collect();
        for host in &stores {
            fixture.hosts[host.as_str()].stop().await;
        }
        let refused = reachable(&declaration, &reach, &BTreeSet::new()).await;
        assert!(refused.is_err(), "no store host answers");
        let starting = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            for host in &stores {
                fixture.hosts[host.as_str()].start().await;
            }
        };
        let (answered, ()) =
            tokio::join!(reachable(&declaration, &reach, &stores), starting);
        let answered: BTreeSet<Name> = answered
            .expect("the store hosts answer once restarted")
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert!(!answered.is_empty());
        reach.endpoint().close().await;
        fixture.quiet(&[]);
    })
    .await;
}

// A host this `deploy` creates, as the accounts section creates a cloud host's instance, is not
// asked for its credential, which its new image holds; every other NixOS host is.
#[tokio::test]
async fn created_hosts_are_not_credential_checked() {
    scenario(|fixture| async move {
        let (_, checked) = fixture.planned(&["b"]).await.expect("the plan");
        assert_eq!(checked, BTreeSet::from([String::from("a")]));
        let (_, checked) = fixture.planned(&[]).await.expect("the plan");
        assert_eq!(
            checked,
            BTreeSet::from([String::from("a"), String::from("b")])
        );
        fixture.quiet(&[]);
    })
    .await;
}

// Each host converges: `a` keeps the system it booted and builds `b`'s, which `b` installs from
// `a`'s blob store and builds nothing; `m` installs its derivation and builds its own. Each
// host's `Status` names the system it runs, `b` opens the secret of its module, and the log
// holds a `Status` of each host, a `Deploy` of each host `a` builds, and the one `Declaration`.
// `b`'s progress goes through the build, with its derivation built, and the fetch, and `m`'s
// through its own build and no fetch, each author's in stage order; none is outstanding once the hosts run
// their systems. A host's process starts again as it switches, which may drop a progress still
// queued.
#[tokio::test]
async fn converge() {
    scenario(|fixture| async move {
        fixture.deploy().await;
        fixture.converged().await;
        let (a, b, m) = (
            fixture.declared_system("a").await,
            fixture.declared_system("b").await,
            fixture.declared_system("m").await,
        );
        let built = |host: &str| -> Vec<System> {
            let built = fixture.hosts[host].store.built().into_iter();
            built.map(nix::test_utils::system).collect()
        };
        assert_eq!(
            built("a"),
            [a.clone(), b.clone()],
            "a's own image, then b's"
        );
        assert_eq!(built("b"), []);
        assert_eq!(built("m"), std::slice::from_ref(&m));
        assert!(fixture.hosts["b"].store.added().contains(b.store_path()));
        assert!(!fixture.hosts["m"].store.added().contains(m.store_path()));
        for (host, system) in [("a", &a), ("b", &b), ("m", &m)] {
            assert_eq!(fixture.hosts[host].running(), *system, "{host}");
            assert!(
                fixture
                    .statuses(host)
                    .await
                    .iter()
                    .any(|status| status.system == *system)
            );
        }
        assert_eq!(
            fixture.hosts["b"].opened("greeting").as_deref(),
            Some("first")
        );
        let deploys = fixture.records::<protocol::Deploy>().await;
        let deployed: BTreeSet<Id<Host>> =
            deploys.iter().map(|deploy| deploy.payload.host).collect();
        assert_eq!(
            deployed,
            BTreeSet::from([fixture.hosts["a"].id, fixture.hosts["b"].id])
        );
        // Each author's stages in the log's order, which holds them in order, then every stage.
        let stages = |progress: &[Record<protocol::Progress>]| -> BTreeSet<Stage> {
            let authors: BTreeSet<_> = progress.iter().map(|record| record.author).collect();
            for author in authors {
                let authored = progress.iter().filter(|record| record.author == author);
                let stages: Vec<Stage> = authored.map(|record| record.payload.stage).collect();
                assert!(stages.is_sorted(), "{progress:?}");
            }
            progress.iter().map(|record| record.payload.stage).collect()
        };
        let counted = |record: &Record<protocol::Progress>| {
            let counts = record.payload.counts;
            let built = counts.is_some_and(|counts| counts == Counts::derivations(1, 1));
            record.payload.stage == Stage::Build && built
        };
        let fetched = |progress: &[Record<protocol::Progress>]| {
            let fetches =
                |record: &Record<protocol::Progress>| record.payload.stage == Stage::Fetch;
            progress.iter().any(counted) && progress.iter().any(fetches)
        };
        let b_progress = fixture.progress("b", "b's build and fetch", fetched).await;
        let b_stages = stages(&b_progress);
        assert!(
            b_stages.is_superset(&BTreeSet::from([Stage::Build, Stage::Fetch])),
            "{b_progress:?}"
        );
        let built = |progress: &[Record<protocol::Progress>]| {
            let builds = |record: &Record<protocol::Progress>| record.payload.stage == Stage::Build;
            progress.iter().any(builds)
        };
        let m_progress = fixture.progress("m", "m's build", built).await;
        assert!(
            !stages(&m_progress).contains(&Stage::Fetch),
            "{m_progress:?}"
        );
        fixture
            .progressed("no progress outstanding", |folds, progresses| {
                fixture
                    .hosts
                    .values()
                    .all(|host| folds.progress(progresses, host.id).is_none())
            })
            .await;
        fixture.quiet(&[]);
    })
    .await;
}

// A module added to `b` plans `b` changed and the other hosts unchanged; `deploy` exits 0 once
// `b` runs the system that lists it, and `a` and `m` append no `Status`.
#[tokio::test]
async fn change() {
    scenario(|mut fixture| async move {
        fixture.deploy().await;
        fixture.converged().await;
        let (a, m) = (fixture.statuses("a").await, fixture.statuses("m").await);
        fixture.declare("b", &["reader", "extra"]);
        let deployed = fixture.deploy().await;
        assert_eq!(deployed.code, ExitCode::SUCCESS);
        assert_eq!(deployed.planned(Change::Changes), BTreeSet::from(["b"]));
        assert_eq!(
            deployed.planned(Change::Unchanged),
            BTreeSet::from(["a", "m"])
        );
        fixture.converged().await;
        assert!(fixture.running("b").lists("extra"));
        assert_eq!(fixture.statuses("a").await, a);
        assert_eq!(fixture.statuses("m").await, m);
        fixture.quiet(&[]);
    })
    .await;
}

// A secret resealed alone changes `b`'s system, which reads it: `b` switches, its process
// starts again, and opens the new plaintext.
#[tokio::test]
async fn secret() {
    scenario(|fixture| async move {
        fixture.deploy().await;
        fixture.converged().await;
        let starts = fixture.hosts["b"].starts();
        fixture.seal(GREETING, "second");
        let deployed = fixture.deploy().await;
        assert_eq!(deployed.code, ExitCode::SUCCESS);
        assert_eq!(deployed.planned(Change::Changes), BTreeSet::from(["b"]));
        fixture.converged().await;
        eventually("b to open the new secret", || {
            fixture.hosts["b"].opened("greeting").as_deref() == Some("second")
        })
        .await;
        assert!(fixture.hosts["b"].starts() > starts);
        fixture.quiet(&[]);
    })
    .await;
}

// A system that fails to build: `a`'s build for `b` appends a failed `Deploy`, and `m`, which
// builds its own, appends a failed `Status`, once; `deploy` exits 1, `b` and `m` keep the systems
// they ran, and each one's progress stops at the build. The failure stands until the next
// `Declaration`: the repaired declaration converges.
#[tokio::test]
async fn failed_build() {
    scenario(|mut fixture| async move {
        fixture.deploy().await;
        fixture.converged().await;
        let (b, m) = (fixture.hosts["b"].running(), fixture.hosts["m"].running());
        fixture.declare("b", &["reader", "unbuildable"]);
        fixture.declare("m", &["unbuildable"]);
        let deployed = fixture.deploy().await;
        assert_eq!(deployed.code, ExitCode::FAILURE);
        let declarations = fixture.records::<Declaration>().await;
        let newest = declarations.last().expect("a declaration").offset;
        let b_id = fixture.hosts["b"].id;
        // `deploy` may end on `m`'s failure before `a` appends `b`'s `Deploy`.
        fixture
            .until("a's deploy of b", |folds| {
                folds
                    .deploy(b_id)
                    .is_some_and(|deploy| deploy.payload.declaration == newest)
            })
            .await;
        let deploys = fixture.records::<protocol::Deploy>().await;
        let failed_deploy = deploys.iter().find(|deploy| {
            deploy.payload.host == fixture.hosts["b"].id && deploy.payload.declaration == newest
        });
        let failed_deploy = failed_deploy.expect("b's deploy");
        assert!(
            failed_deploy
                .payload
                .result
                .as_ref()
                .is_err_and(|error| error.contains("unbuildable")),
            "{failed_deploy:?}"
        );
        settle().await;
        let unbuildable = fixture.declared_system("m").await;
        assert_eq!(failed(&fixture.statuses("m").await, &unbuildable), 1);
        fixture.stopped("b", Stage::Build).await;
        fixture.stopped("m", Stage::Build).await;
        assert_eq!(fixture.hosts["b"].running(), b);
        assert_eq!(fixture.hosts["m"].running(), m);
        fixture.declare("b", &["reader"]);
        fixture.declare("m", &[]);
        let deployed = fixture.deploy().await;
        assert_eq!(deployed.code, ExitCode::SUCCESS);
        fixture.converged().await;
        fixture.quiet(&[("a", "unbuildable"), ("m", "unbuildable")]);
    })
    .await;
}

// A system that fails to switch: `b` appends one failed `Status` and keeps the system it ran, its
// progress stopped at the switch, `deploy` exits 1, and the failure is not tried again while its
// declaration is the newest. The repaired declaration converges.
#[tokio::test]
async fn failed_switch() {
    scenario(|mut fixture| async move {
        fixture.deploy().await;
        fixture.converged().await;
        let good = fixture.hosts["b"].running();
        fixture.declare("b", &["reader", "broken"]);
        let deployed = fixture.deploy().await;
        assert_eq!(deployed.code, ExitCode::FAILURE);
        assert_eq!(deployed.planned(Change::Changes), BTreeSet::from(["b"]));
        settle().await;
        let broken = fixture.declared_system("b").await;
        assert_eq!(failed(&fixture.statuses("b").await, &broken), 1);
        fixture.stopped("b", Stage::Switch).await;
        assert_eq!(fixture.hosts["b"].running(), good);
        fixture.declare("b", &["reader"]);
        let deployed = fixture.deploy().await;
        assert_eq!(deployed.code, ExitCode::SUCCESS);
        fixture.converged().await;
        assert_eq!(fixture.hosts["b"].running(), good);
        fixture.quiet(&[("b", "failed to switch")]);
    })
    .await;
}

// `a`, the log's host, stops and starts again over its state directory, and so does `b`: the log
// holds every record it held, `b` appends no `Status` for the system it ran before, a fold that
// ran across the outage reads the `Declaration` appended after it, and that `deploy` finds every
// host unchanged.
#[tokio::test]
async fn away_and_back() {
    scenario(|mut fixture| async move {
        fixture.deploy().await;
        fixture.converged().await;
        let declarations = fixture.records::<Declaration>().await;
        let deploys = fixture.records::<protocol::Deploy>().await;
        let statuses = fixture.records::<protocol::Status>().await;
        let b = fixture.statuses("b").await;
        let mut following = fixture.folds().await;
        for host in ["a", "b"] {
            let running = fixture.hosts[host].running();
            fixture.host(host).stop().await;
            fixture.host(host).start().await;
            assert_eq!(fixture.hosts[host].running(), running);
        }
        settle().await;
        assert!(
            fixture
                .records::<Declaration>()
                .await
                .starts_with(&declarations)
        );
        assert!(
            fixture
                .records::<protocol::Deploy>()
                .await
                .starts_with(&deploys)
        );
        assert!(
            fixture
                .records::<protocol::Status>()
                .await
                .starts_with(&statuses)
        );
        assert_eq!(fixture.statuses("b").await, b);
        let deployed = fixture.deploy().await;
        assert_eq!(deployed.code, ExitCode::SUCCESS);
        assert!(
            deployed
                .changes
                .values()
                .all(|change| *change == Change::Unchanged)
        );
        let held = declarations.last().expect("a declaration").offset;
        let newer = following.wait_for(|folds| {
            folds
                .declaration()
                .is_some_and(|newest| newest.offset > held)
        });
        tokio::time::timeout(WAIT, newer)
            .await
            .expect("the fold reads the new declaration")
            .expect("the fold");
        fixture.quiet(&[]);
    })
    .await;
}

// Each host's state directory is emptied of all but the log and the blob store while its process
// is stopped: `b` appends no `Status`, `a`'s out-links stay gone until the next `deploy`, whose
// `Declaration` `a` builds each system for again, linking it, and the log holds every record it
// held.
#[tokio::test]
async fn wiped_state() {
    scenario(|mut fixture| async move {
        fixture.deploy().await;
        fixture.converged().await;
        eventually("a's out-links", || fixture.hosts["a"].links().len() == 2).await;
        let declarations = fixture.records::<Declaration>().await;
        let deploys = fixture.records::<protocol::Deploy>().await;
        let b = fixture.statuses("b").await;
        fixture.host("b").wipe().await;
        settle().await;
        assert_eq!(fixture.statuses("b").await, b);
        assert_eq!(
            fixture.hosts["b"].opened("greeting").as_deref(),
            Some("first")
        );
        fixture.host("a").wipe().await;
        settle().await;
        assert_eq!(fixture.hosts["a"].links(), BTreeSet::new());
        let deployed = fixture.deploy().await;
        assert_eq!(deployed.code, ExitCode::SUCCESS);
        assert!(
            deployed
                .changes
                .values()
                .all(|change| *change == Change::Unchanged)
        );
        let held = declarations.last().expect("a declaration").offset;
        fixture
            .until("a to build each system again", |folds| {
                folds
                    .declaration()
                    .is_some_and(|newest| newest.offset > held)
                    && folds.unbuilt(fixture.hosts["a"].id).is_empty()
            })
            .await;
        eventually("a's out-links again", || {
            fixture.hosts["a"].links().len() == 2
        })
        .await;
        assert!(
            fixture
                .records::<Declaration>()
                .await
                .starts_with(&declarations)
        );
        assert!(
            fixture
                .records::<protocol::Deploy>()
                .await
                .starts_with(&deploys)
        );
        assert_eq!(fixture.statuses("b").await, b);
        fixture.quiet(&[]);
    })
    .await;
}

// An interrupt while `deploy` follows the locket, `b` yet to converge with its process stopped,
// ends it with 130, and the hosts converge after. A fetch from `deploy`'s store under way as it
// exits fails.
#[tokio::test]
async fn interruption() {
    scenario(|mut fixture| async move {
        fixture.host("b").stop().await;
        let deployed = fixture.deploy_until(std::future::ready(Ok(()))).await;
        assert_eq!(deployed.code, ExitCode::from(130));
        fixture.host("b").start().await;
        fixture.converged().await;
        fixture.quiet(&[("deploy", "get request failed")]);
    })
    .await;
}

/// Returns how the log's id answers the test's reader as a follower, within a second.
async fn asked(fixture: &Fixture) -> Asked {
    let log = fixture
        .root()
        .child(&CLUSTER.parse().expect("a name"))
        .log()
        .id();
    log::server::ask(fixture.reader.endpoint(), log, Duration::from_secs(1)).await
}

/// Returns the mode of the log's store of `host`, whose process is stopped.
fn mode(fixture: &Fixture, host: &str) -> Mode {
    let dir = fixture.hosts[host].dir.join("state").join("log");
    Server::open(dir, |_, _| true).expect("the store").mode()
}

/// The `Declaration`s, `Deploy`s and `Status`es a log holds.
#[derive(Debug, PartialEq)]
struct Held {
    declarations: Vec<Record<Declaration>>,
    deploys: Vec<Record<protocol::Deploy>>,
    statuses: Vec<Record<protocol::Status>>,
}

impl Held {
    /// Returns every `Declaration`, `Deploy` and `Status` the log of `fixture` holds.
    async fn read(fixture: &Fixture) -> Held {
        Held::of(&fixture.reader.log().0).await
    }

    /// Returns every `Declaration`, `Deploy` and `Status` `log` holds.
    async fn of(log: &Log) -> Held {
        async fn all<T: Payload + Clone + Send + Sync + 'static>(log: &Log) -> Vec<Record<T>> {
            let records = log.fold(Vec::<Record<T>>::push).await.expect("the records");
            records.borrow().clone()
        }
        Held {
            declarations: all(log).await,
            deploys: all(log).await,
            statuses: all(log).await,
        }
    }

    /// Requires `after` to hold every record this holds, each at its offset, with its time and
    /// author.
    fn kept_in(&self, after: &Held) {
        assert!(after.declarations.starts_with(&self.declarations));
        assert!(after.deploys.starts_with(&self.deploys));
        assert!(after.statuses.starts_with(&self.statuses));
    }
}

/// Requires `b` to lead the log and `a` to run without the log's seed: `b`'s system carries it,
/// and the log answers with `a` stopped, holding every record of `before`; `a`'s store follows
/// `b`'s log. `a` starts again.
async fn moved_to_b(fixture: &Fixture, before: &Held) {
    fixture.converged().await;
    assert!(fixture.running("a").process.log.is_none());
    assert!(fixture.running("b").process.log.is_some());
    fixture.hosts["a"].stop().await;
    before.kept_in(&Held::read(fixture).await);
    assert_eq!(mode(fixture, "a"), Mode::Replica);
    fixture.hosts["a"].start().await;
}

/// Waits until `host`'s store holds every `Declaration`, `Deploy` and `Status` of the log, each at
/// its offset, with its time and author: `host` stops while its store is read, and starts again.
async fn replicated(fixture: &Fixture, host: &str) {
    let node = &fixture.hosts[host];
    let dir = node.dir.join("state").join("log");
    let copied = async {
        loop {
            let held = Held::read(fixture).await;
            node.stop().await;
            let store = Server::open(&dir, |_, _| true).expect("the store");
            let copy = Held::of(&store.client(fixture.reader.endpoint())).await;
            drop(store);
            node.start().await;
            if copy == held {
                return;
            }
            tokio::time::sleep(BACKOFF).await;
        }
    };
    tokio::time::timeout(WAIT, copied)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for `{host}` to hold the log"));
}

// Each store host after the first keeps a copy of the log: `b` holds every record `a`'s log holds;
// once `a`'s process ends and starts again, `b` follows it again and holds what a second `deploy`
// appends; naming `b` first then moves the log to it from the copy it holds, and `a` keeps a copy
// of `b`'s.
#[tokio::test]
async fn store_hosts_replicate_the_log() {
    scenario(|mut fixture| async move {
        fixture.deploy().await;
        fixture.converged().await;
        replicated(&fixture, "b").await;
        fixture.hosts["a"].stop().await;
        fixture.hosts["a"].start().await;
        fixture.declare("b", &["reader", "extra"]);
        let deployed = fixture.deploy().await;
        assert_eq!(deployed.code, ExitCode::SUCCESS);
        fixture.converged().await;
        replicated(&fixture, "b").await;
        let before = Held::read(&fixture).await;
        fixture.move_log("b");
        let deployed = fixture.deploy().await;
        assert_eq!(deployed.code, ExitCode::SUCCESS);
        moved_to_b(&fixture, &before).await;
        replicated(&fixture, "a").await;
        fixture.quiet(&[]);
    })
    .await;
}

// A declaration that names `b` for the log moves it there in one `deploy`: `b` follows `a`'s log
// into its own store, `a` keeps its system until it has handed the log over, and `b` leads it
// from the end marker; every record is on `b` at its offset, every host reports on `b`'s log, and
// a second `deploy` publishes through it.
#[tokio::test]
async fn moving_the_log() {
    scenario(|mut fixture| async move {
        fixture.deploy().await;
        fixture.converged().await;
        let before = Held::read(&fixture).await;
        fixture.move_log("b");
        let deployed = fixture.deploy().await;
        assert_eq!(deployed.code, ExitCode::SUCCESS);
        assert_eq!(
            deployed.planned(Change::Changes),
            BTreeSet::from(["a", "b"])
        );
        moved_to_b(&fixture, &before).await;
        fixture.declare("b", &["reader", "extra"]);
        let deployed = fixture.deploy().await;
        assert_eq!(deployed.code, ExitCode::SUCCESS);
        fixture.converged().await;
        assert!(fixture.running("b").lists("extra"));
        fixture.quiet(&[]);
    })
    .await;
}

// A move to `b` while `b` is down changes nothing: `a` keeps the log and its system, across a
// restart of its own, and `deploy` waits until interrupted. Once `b` comes up, the move completes.
#[tokio::test]
async fn moving_the_log_to_a_host_that_is_down() {
    scenario(|mut fixture| async move {
        fixture.deploy().await;
        fixture.converged().await;
        let before = Held::read(&fixture).await;
        let system = fixture.hosts["a"].running();
        fixture.hosts["b"].stop().await;
        fixture.move_log("b");
        let deployed = fixture.deploy_until(async {
            settle().await;
            Ok(())
        });
        assert_eq!(deployed.await.code, ExitCode::from(130));
        for restarted in [false, true] {
            if restarted {
                fixture.hosts["a"].stop().await;
                fixture.hosts["a"].start().await;
            }
            settle().await;
            assert_eq!(
                fixture.hosts["a"].running(),
                system,
                "restarted: {restarted}"
            );
            assert_eq!(fixture.records::<Declaration>().await.len(), 2);
        }
        fixture.hosts["b"].start().await;
        moved_to_b(&fixture, &before).await;
        fixture.quiet(&[]);
    })
    .await;
}

// `a` is down when `b` first starts on the system that gives it the log's seed: `b`'s store,
// which its process made a replica before switching, waits for the log, so nothing serves it,
// across a restart of `b`; once `a` returns, `b` follows it and the move completes.
#[tokio::test]
async fn moving_the_log_while_its_leader_is_down() {
    scenario(|mut fixture| async move {
        fixture.deploy().await;
        fixture.converged().await;
        let before = Held::read(&fixture).await;
        fixture.hosts["b"].pause_next_restart();
        fixture.move_log("b");
        let (interrupt, interrupted) = oneshot::channel();
        let deployed = fixture.deploy_until(async move {
            interrupted.await.ok();
            Ok(())
        });
        let moved = async {
            eventually("b to switch to the system with the log's seed", || {
                !fixture.hosts["b"].serving() && fixture.running("b").process.log.is_some()
            })
            .await;
            fixture.hosts["a"].stop().await;
            for _ in 0..2 {
                fixture.hosts["b"].start().await;
                settle().await;
                assert_eq!(asked(&fixture).await, Asked::Unanswered);
                fixture.hosts["b"].stop().await;
            }
            assert_eq!(mode(&fixture, "b"), Mode::Replica);
            fixture.hosts["b"].start().await;
            fixture.hosts["a"].start().await;
            interrupt.send(()).ok();
        };
        let (deployed, ()) = tokio::join!(deployed, moved);
        assert_eq!(deployed.code, ExitCode::from(130));
        moved_to_b(&fixture, &before).await;
        fixture.quiet(&[]);
    })
    .await;
}

// `b` crashes once it leads from the end marker and before it acknowledges it: `a`, whose log has
// ended, serves it to `b` alone and takes no append; `b` starts again, follows `a` to the marker,
// acknowledges it again, and leads, and `a` hands the log over.
#[tokio::test]
async fn follower_crashes_before_it_acknowledges_the_end() {
    scenario(|mut fixture| async move {
        fixture.deploy().await;
        fixture.converged().await;
        let before = Held::read(&fixture).await;
        fixture.hosts["b"].crash_at("leading from end of log");
        fixture.move_log("b");
        let deployed = fixture.deploy().await;
        assert_eq!(deployed.code, ExitCode::SUCCESS);
        moved_to_b(&fixture, &before).await;
        assert!(fixture.hosts["b"].crashed());
        fixture.quiet(&[
            ("b", "the process crashed"),
            ("b", "Endpoint dropped without calling `Endpoint::close`"),
        ]);
    })
    .await;
}

// A `deploy` whose own build fails changes nothing: the accounts section, whose plan holds
// changes, does not run, and the log holds no `Declaration`.
#[tokio::test]
async fn a_build_here_that_fails_changes_nothing() {
    scenario(|fixture| async move {
        let declaration = fixture.declaration();
        let root = fixture.root();
        let endpoint = loopback(&fixture.lookup, (Ipv4Addr::LOCALHOST, 0).into());
        let reach = Reach::declared(&declaration, &root, endpoint)
            .await
            .expect("the locket's reach");
        fixture.lookup.set_endpoint_info(reach.endpoint().addr());
        let (code, summary) = reach
            .close_after(async {
                let mut daemon = Daemon::connect(fixture.store.socket())
                    .await
                    .expect("the store");
                let credentials = Credentials::held(&declaration, &root);
                let evaluation = Evaluation {
                    declaration: &declaration,
                    store: &fixture.store,
                };
                let layout = Layout::default();
                let live = Live::new(&layout);
                let machines = Context::new(
                    &declaration,
                    &reach,
                    &evaluation,
                    None,
                    &credentials,
                    oneshot::channel().0,
                    std::future::ready(BTreeSet::new()),
                    &mut daemon,
                    &layout,
                    &live,
                )
                .await
                .map(Some);
                let accounts = accounts::tests::unopened();
                assert_eq!(accounts.count().of(Mark::New), 1, "the accounts' plan");
                let fails = async |_: &Plan, _: &mut Context<'_>, _: &BTreeSet<Name>| {
                    Err(anyhow!("failed to build the system of host `m`"))
                };
                let verb = Verb::Deploy {
                    ask: false,
                    reboot: false,
                };
                sections(machines, Ok(accounts), fails, &None, verb, layout, &live).await
            })
            .await;
        reach.endpoint().close().await;
        assert_eq!(code, ExitCode::FAILURE);
        assert_eq!(summary.failed, BTreeSet::from(["machines"]));
        assert_eq!(summary.changes, Count::default());
        assert!(fixture.records::<Declaration>().await.is_empty());
        fixture.quiet(&[]);
    })
    .await;
}
