//! A host's process on a platform of a test's: [`serve`] over a [`Platform`], which reports
//! through a [`Reporter`] and spawns its own tasks into a [`Supervisor`], and the events it logs
//! unless `RUST_LOG` names others, [`EVENTS`]; and [`Locket`], a locket of such hosts in one
//! process. The `test-utils` feature exports them, for tests of crates that run hosts in one
//! process; a build of a program leaves the feature off.
//!
//! Each host of a [`Locket`] is a [`Node`]: a machine, its directory, a [`Store`] served on a
//! socket in it, and loopback ports of its own ([`Port`]), found through one [`MemoryLookup`]
//! with relays disabled. Each process of a machine is [`serve`] on a [`Machine`], on a thread
//! and a runtime of its own, which end with it as a process's tasks end with its exit; the
//! machine starts it again when it stops, as a service manager does. A system is the file
//! [`Composed`] writes: the host, its modules and its process. A machine's switch points its
//! link at the system, and starts the process again when the system's process configuration
//! differs; a system listing `broken` fails to switch, its failure inside `Ok`, as a Mac's does.
//! Reconciles back off from [`BACKOFF`], so a scenario takes a second or so.
//!
//! Each machine's events at `warn` and above that a host's process logs ([`EVENTS`]) are kept by
//! host, with the test's own, and each scenario names those it causes ([`Locket::quiet`]).

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{BuildHasher as _, Hasher as _, RandomState};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Result, anyhow};
use futures_util::{Stream, stream};
use identity::{Credential, EndpointId, Host, Id, Names, Root, Seed};
use iroh::address_lookup::EndpointInfo;
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::{Builder, presets};
use iroh::{Endpoint, RelayMode};
use log::{Log, Payload, Record};
use nix::test_utils::Store;
use nix::{Derivation, System};
use protocol::admission::Client;
use protocol::fold::Ref;
use protocol::process::Process;
use protocol::{Declaration, Folds, Progress, Progresses, Relay, Stage, Status};
use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, watch};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber, warn};
use tracing_subscriber::layer::{Context, SubscriberExt as _};
use tracing_subscriber::{EnvFilter, Layer};

pub use crate::platform::{Bound, Platform, Reporter};
pub use crate::serve::{EVENTS, serve};
pub use crate::tasks::supervisor::{Restart, Supervisor, Task};

/// The first wait after a failed reconcile.
pub const BACKOFF: Duration = Duration::from_millis(50);

/// The longest a scenario waits for the locket to reach a state.
pub const WAIT: Duration = Duration::from_secs(60);

/// What a system is composed of: the host, its modules, and what its process reads, which a
/// machine's switch compares.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Composed {
    /// The host's name; empty in the base system.
    pub host: String,
    /// Each module part it imports, as `modules/<module>/<part>`.
    pub modules: Vec<String>,
    /// What its process reads.
    pub process: Process,
}

impl Composed {
    /// Returns the system at `system` in `store`.
    #[must_use]
    pub fn read(store: &Store, system: &System) -> Composed {
        let contents = store
            .contents(system.store_path())
            .expect("the system held");
        toml::from_str(std::str::from_utf8(&contents).expect("text")).expect("a composed system")
    }

    /// Returns whether the system imports the module `module`, through its one part.
    #[must_use]
    pub fn lists(&self, module: &str) -> bool {
        self.modules.contains(&format!("modules/{module}/{module}"))
    }

    /// Returns the derivation of the system in `store`: it builds a file holding `self`, unless
    /// it lists `unbuildable`.
    #[must_use]
    pub fn derivation(&self, store: &Store) -> Derivation<System> {
        let built = if self.lists("unbuildable") {
            Err("the module `unbuildable` fails to build".to_owned())
        } else {
            Ok(toml::to_string(self).expect("a composed system serialises"))
        };
        store.derivation(&format!("system-{}", self.host), built)
    }

    /// Returns the base system in `store`: composed of no host, no module and the default
    /// process, so one system whatever host boots it.
    #[must_use]
    pub fn base(store: &Store) -> System {
        let text = toml::to_string(&Composed::default()).expect("a composed system serialises");
        nix::test_utils::system(store.add("system-base", text.as_bytes(), []))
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

/// Returns the system the machine in `dir` runs, which its link `current` names.
fn running(dir: &Path) -> System {
    let path = fs_err::read_to_string(dir.join("current")).expect("the running system");
    nix::test_utils::system(path.trim().parse().expect("a store path"))
}

impl Platform for Machine {
    fn state(&self) -> &Path {
        &self.state
    }

    fn ready(&self) -> Result<()> {
        Ok(())
    }

    /// Appends the `Status` of the system the machine runs, as a Mac's does.
    async fn report(&self, reporter: &mut Reporter<'_>) -> Result<System> {
        let running = running(&self.dir);
        reporter
            .append(&Status::new(running.clone(), Ok(())))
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
        let current = Composed::read(&self.store, &running(&self.dir));
        fs_err::write(self.dir.join("current"), system.to_string())?;
        if current.process != target.process {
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
/// finding others through `lookup`, its TLS a host's ([`identity::tls::quic_provider`]).
#[must_use]
pub fn loopback(lookup: &MemoryLookup, address: SocketAddr) -> Builder {
    Endpoint::builder(presets::Empty)
        .crypto_provider(identity::tls::quic_provider())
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
pub struct Warnings(Arc<Mutex<Vec<String>>>);

impl Warnings {
    fn taken(&self) -> Vec<String> {
        std::mem::take(&mut *lock(&self.0))
    }
}

impl<S: Subscriber> Layer<S> for Warnings {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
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
        lock(&self.0).push(fields.0);
    }
}

/// The message of the event a machine's process crashes at, once, while the test has set one.
#[derive(Debug, Clone, Default)]
struct Crash(Arc<Mutex<Option<&'static str>>>);

impl<S: Subscriber> Layer<S> for Crash {
    /// Panics at the event whose message is the one set, which unwinds the process's thread as a
    /// kill ends a process.
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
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

/// A host's machine: its thread, its directory, its store, its service manager, whether its next
/// restart waits for the test, the event its process crashes at, whether its process serves, and
/// its warnings.
#[derive(Debug)]
pub struct Node {
    /// The host's id.
    pub id: Id<Host>,
    /// The machine's directory.
    pub dir: PathBuf,
    /// The machine's nix store.
    pub store: Store,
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

impl Node {
    /// Starts the machine of the host `names` names, whose root seed is the file `root`, in
    /// `dir`, stopped, on a thread named for it; its endpoint binds a loopback address of its
    /// own, which `lookup` finds.
    fn spawn(root: &Path, names: Names, id: Id<Host>, dir: &Path, lookup: &MemoryLookup) -> Node {
        fs_err::create_dir_all(dir.join("state")).expect("the state directory");
        let (control, _) = watch::channel(Run::Stopped);
        let control = Arc::new(control);
        let (serving, up) = watch::channel(Up::default());
        let (stored, store) = std::sync::mpsc::channel();
        let warnings = Warnings::default();
        let pause = Arc::new(AtomicBool::new(false));
        let crash = Crash::default();
        let thread = names.host.to_string();
        let machine = Booted {
            root: root.to_owned(),
            names,
            dir: dir.to_owned(),
            lookup: lookup.clone(),
            control: Arc::clone(&control),
            pause: Arc::clone(&pause),
            crash: crash.clone(),
            warnings: warnings.clone(),
        };
        let thread = std::thread::Builder::new()
            .name(thread)
            .spawn(move || {
                let _default =
                    tracing::subscriber::set_default(subscriber(&machine.warnings, None));
                runtime().block_on(machine.run(serving, stored));
            })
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
    pub async fn start(&self) {
        self.control.send_replace(Run::Serving);
        let mut up = self.up.clone();
        up.wait_for(|up| up.serving).await.expect("the machine");
    }

    /// Stops the process, and returns once it has stopped.
    pub async fn stop(&self) {
        self.control.send_replace(Run::Stopped);
        let mut up = self.up.clone();
        up.wait_for(|up| !up.serving).await.expect("the machine");
    }

    /// Has the machine's next switch that starts the process again stop it instead, and wait
    /// for the test to start it.
    pub fn pause_next_restart(&self) {
        self.pause.store(true, Ordering::SeqCst);
    }

    /// Has the process crash at the next event whose message is `message`, as a process killed
    /// at that point of its work.
    pub fn crash_at(&self, message: &'static str) {
        *lock(&self.crash.0) = Some(message);
    }

    /// Returns whether the process crashed at the event [`Node::crash_at`] named.
    #[must_use]
    pub fn crashed(&self) -> bool {
        lock(&self.crash.0).is_none()
    }

    /// Returns whether the process serves.
    #[must_use]
    pub fn serving(&self) -> bool {
        self.up.borrow().serving
    }

    /// Returns the system the machine runs.
    #[must_use]
    pub fn running(&self) -> System {
        running(&self.dir)
    }

    /// Returns what the system the machine runs is composed of.
    #[must_use]
    pub fn composed(&self) -> Composed {
        Composed::read(&self.store, &self.running())
    }

    /// Returns the plaintext of this process's user's secret `name` opened, `None` while none
    /// is.
    #[must_use]
    pub fn opened(&self, name: &str) -> Option<String> {
        let user = uzers::get_current_username().expect("this process's user");
        std::fs::read_to_string(self.dir.join("secrets").join(user).join(name)).ok()
    }

    /// Returns how many times the process has started.
    #[must_use]
    pub fn starts(&self) -> u64 {
        self.up.borrow().starts
    }

    /// Returns the names of the builder's out-links in the state directory.
    #[must_use]
    pub fn links(&self) -> BTreeSet<String> {
        let systems = self.dir.join("state/builder/systems");
        let entries = std::fs::read_dir(systems).into_iter().flatten();
        let names = entries.map(|entry| entry.expect("an entry").file_name());
        names
            .map(|name| name.to_string_lossy().into_owned())
            .collect()
    }

    /// Stops the process, empties its state directory of all but the log and the blob store,
    /// and starts it again.
    pub async fn wipe(&self) {
        self.stop().await;
        for entry in fs_err::read_dir(self.dir.join("state")).expect("the state directory") {
            let path = entry.expect("an entry").path();
            let name = path.file_name().and_then(|name| name.to_str());
            if !matches!(name, Some("log" | "blobs")) {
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

/// Returns a runtime on the current thread.
fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
}

/// A machine's parts, each its own: the host's root seed's file and names, its directory, the
/// lookup its endpoints are found through, its service manager, whether its next restart waits,
/// the event its process crashes at, and its warnings.
struct Booted {
    root: PathBuf,
    names: Names,
    dir: PathBuf,
    lookup: MemoryLookup,
    control: Arc<watch::Sender<Run>>,
    pause: Arc<AtomicBool>,
    crash: Crash,
    warnings: Warnings,
}

impl Booted {
    /// Runs the machine: serves its store, sends it on `stored`, then runs its process each time
    /// its service manager asks, on a thread and a runtime of its own, telling `serving` whether
    /// it serves, until the machine is gone. A process that fails or crashes starts again after
    /// [`BACKOFF`], and one that exits starts again at once, as systemd's `Restart=always` does.
    async fn run(self, serving: watch::Sender<Up>, stored: std::sync::mpsc::Sender<Store>) {
        let dir = &self.dir;
        let store = Store::serve(&dir.join("nix.sock"));
        stored.send(store.clone()).expect("the test");
        let (address, log) = (Arc::new(Port::new()), Arc::new(Port::new()));
        let mut runs = self.control.subscribe();
        loop {
            let run = runs
                .wait_for(|run| matches!(run, Run::Serving | Run::Restart | Run::Gone))
                .await
                .map_or(Run::Gone, |run| *run);
            if run == Run::Gone {
                return;
            }
            self.control.send_replace(Run::Serving);
            let config = dir.join("config.toml");
            let process = Composed::read(&store, &running(dir)).process;
            let process = toml::to_string(&process).expect("a process serialises");
            fs_err::write(&config, process).expect("the process configuration");
            let root = Seed::read(&self.root).expect("the root seed");
            let credential = Credential::new(&root, self.names.clone(), None);
            let bound = Arc::new(Mutex::new(Vec::new()));
            let machine = Machine {
                dir: dir.clone(),
                state: dir.join("state"),
                store: store.clone(),
                address: Arc::clone(&address),
                log: Arc::clone(&log),
                lookup: self.lookup.clone(),
                bound: Arc::clone(&bound),
                control: Arc::clone(&self.control),
                pause: Arc::clone(&self.pause),
            };
            serving.send_modify(|up| {
                up.serving = true;
                up.starts += 1;
            });
            let (ended, exited) = oneshot::channel();
            let secrets = dir.join("secrets");
            let (warnings, crash) = (self.warnings.clone(), self.crash.clone());
            let process = move || {
                let _default =
                    tracing::subscriber::set_default(subscriber(&warnings, Some(&crash)));
                let runtime = runtime();
                let served = runtime.block_on(serve(machine, credential, &config, Some(&secrets)));
                // Every task the process spawned ends with its runtime, as with its exit.
                drop(runtime);
                ended.send(served).ok();
            };
            std::thread::Builder::new()
                .name(self.names.host.to_string())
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
                if self.lookup.get_endpoint_info(found.endpoint_id).as_ref() == Some(&found) {
                    self.lookup.remove_endpoint_info(found.endpoint_id);
                }
            }
            serving.send_modify(|up| up.serving = false);
            if let Err(error) = served {
                warn!(error = %format_args!("{error:#}"), "the process failed");
                tokio::time::sleep(BACKOFF).await;
            }
        }
    }
}

/// A locket in one process: its directory, which holds each machine and whatever the test
/// writes, the root seed's file, the lookup every endpoint is found through, the machines by
/// host, an admitted client of the locket that reads the log, and the test's warnings.
#[derive(Debug)]
pub struct Locket {
    /// The machines, by host.
    pub hosts: BTreeMap<String, Node>,
    /// The lookup every endpoint is found through.
    pub lookup: MemoryLookup,
    reader: Client,
    log: Id<identity::Log>,
    seed: Seed<identity::Locket>,
    warnings: Warnings,
    root: PathBuf,
    dir: tempfile::TempDir,
}

impl Locket {
    /// Returns the locket `name` under a root seed of its own, with a machine for each of `hosts`,
    /// each stopped, booting what [`Locket::boot`] writes; the test's events at `warn` and above
    /// go into `warnings`.
    pub async fn new(name: &str, hosts: &[&str], warnings: &Warnings) -> Locket {
        let dir = tempfile::tempdir().expect("a directory");
        let root = dir.path().join("root.seed");
        fs_err::write(&root, "07".repeat(32)).expect("the root seed");
        let seed = Seed::<Root>::read(&root).expect("the root seed");
        let locket = seed.child(&name.parse().expect("a name"));
        let lookup = MemoryLookup::new();
        let ids: BTreeMap<&str, Id<Host>> = (hosts.iter())
            .map(|host| (*host, locket.child(&host.parse().expect("a name")).id()))
            .collect();
        let endpoint = loopback(&lookup, (Ipv4Addr::LOCALHOST, 0).into());
        let reader = Client::bind(endpoint, &locket, [])
            .await
            .expect("the reader");
        lookup.set_endpoint_info(reader.endpoint().addr());
        let hosts = (ids.iter())
            .map(|(host, id)| {
                let names = Names {
                    locket: name.parse().expect("a name"),
                    host: host.parse().expect("a name"),
                };
                let node = Node::spawn(
                    &root,
                    names,
                    *id,
                    &dir.path().join("hosts").join(host),
                    &lookup,
                );
                ((*host).to_owned(), node)
            })
            .collect();
        Locket {
            hosts,
            lookup,
            reader,
            log: locket.log().id(),
            seed: locket,
            warnings: warnings.clone(),
            root,
            dir,
        }
    }

    /// Returns the root seed.
    #[must_use]
    pub fn root(&self) -> Seed<Root> {
        Seed::read(&self.root).expect("the root seed")
    }

    /// Returns the locket's seed.
    #[must_use]
    pub fn seed(&self) -> &Seed<identity::Locket> {
        &self.seed
    }

    /// Returns the locket's directory.
    #[must_use]
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// Has `host` boot `system`.
    pub fn boot(&self, host: &str, system: &System) {
        let link = self.hosts[host].dir.join("current");
        fs_err::write(link, system.to_string()).expect("the link");
    }

    /// Starts each machine's process.
    pub async fn start(&self) {
        for host in self.hosts.values() {
            host.start().await;
        }
    }

    /// Returns the reader's endpoint.
    #[must_use]
    pub fn endpoint(&self) -> &Endpoint {
        self.reader.endpoint()
    }

    /// Returns the locket's log, as the reader reaches it, and its id.
    #[must_use]
    pub fn log(&self) -> (Log, Id<identity::Log>) {
        (Log::new(self.endpoint().clone(), self.log), self.log)
    }

    /// Returns the records of `T`'s topic.
    pub async fn records<T: Payload + Clone + Send + Sync + 'static>(&self) -> Vec<Record<T>> {
        let records = self.log().0.fold(Vec::<Record<T>>::push).await;
        records.expect("the records").borrow().clone()
    }

    /// Returns the log's folds.
    pub async fn folds(&self) -> Folds {
        Folds::fold(&self.log().0).await.expect("the folds")
    }

    /// Waits until the log's folds hold `holds`, which `what` names.
    pub async fn until(&self, what: &str, holds: impl FnMut(&Ref<'_>) -> bool) {
        let mut folds = self.folds().await;
        tokio::time::timeout(WAIT, folds.wait_for(holds))
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
            .expect("the folds");
    }

    /// Waits until the log's folds and its `progress` fold hold `holds`, which `what` names.
    pub async fn progressed(
        &self,
        what: &str,
        mut holds: impl FnMut(&Ref<'_>, &Progresses) -> bool,
    ) {
        let mut folds = self.folds().await;
        let mut progresses = self
            .log()
            .0
            .fold(Progresses::insert)
            .await
            .expect("the fold");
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

    /// Waits until every host the newest `Declaration` names runs the system it names.
    pub async fn converged(&self) {
        self.until("the locket to converge", |folds| {
            let Some(newest) = folds.declaration() else {
                return false;
            };
            newest.payload.builds().iter().all(|(host, build)| {
                (folds.running(*host))
                    .is_some_and(|running| running.payload.system == build.system())
            })
        })
        .await;
    }

    /// Returns the system the newest `Declaration` names for `host`.
    pub async fn declared(&self, host: &str) -> System {
        let declarations = self.records::<Declaration>().await;
        let newest = declarations.last().expect("a declaration");
        newest.payload.builds()[&self.hosts[host].id].system()
    }

    /// Returns the `Status`es `host` appended.
    pub async fn statuses(&self, host: &str) -> Vec<Status> {
        let author = EndpointId::from(self.hosts[host].id);
        let records = self.records::<Status>().await.into_iter();
        let authored = records.filter(|record| record.author == author);
        authored.map(|record| record.payload).collect()
    }

    /// Returns each `Progress` of `host`'s way to the system the newest `Declaration` names for it,
    /// in the log's order, once `holds` of them, which `what` names.
    pub async fn progress(
        &self,
        host: &str,
        what: &str,
        holds: impl Fn(&[Record<Progress>]) -> bool,
    ) -> Vec<Record<Progress>> {
        let id = self.hosts[host].id;
        let newest = self.records::<Declaration>().await;
        let newest = newest.last().expect("a declaration").offset;
        let waited = async {
            loop {
                let records = self.records::<Progress>().await.into_iter();
                let progress: Vec<_> = records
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
    pub async fn stopped(&self, host: &str, stage: Stage) {
        let id = self.hosts[host].id;
        let what = format!("{host}'s progress to stop at {stage}");
        self.progressed(&what, |folds, progresses| {
            let progress = folds.progress(progresses, id);
            progress.is_some_and(|progress| progress.payload.stage == stage)
        })
        .await;
    }

    /// Takes every warning each host and the test logged, and requires each to be one of
    /// `expected`: a host's name, or `test`, and a part of the warning.
    pub fn quiet(&self, expected: &[(&str, &str)]) {
        let mut loud = Vec::new();
        let hosts = self.hosts.iter();
        let logged = hosts.map(|(name, host)| (name.as_str(), host.warnings.taken()));
        for (name, warnings) in logged.chain([("test", self.warnings.taken())]) {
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

impl Drop for Locket {
    /// Has every machine end at once, each process closing its endpoints alongside the others',
    /// before each [`Node`] is joined.
    fn drop(&mut self) {
        for host in self.hosts.values() {
            host.control.send_replace(Run::Gone);
        }
    }
}

/// Runs `scenario` with the test's warnings kept into what it is handed.
pub async fn scenario<F: Future<Output = ()>>(scenario: impl FnOnce(Warnings) -> F) {
    let warnings = Warnings::default();
    let _default = tracing::subscriber::set_default(subscriber(&warnings, None));
    scenario(warnings).await;
}

/// Waits until `holds`, which `what` names, checking it every few milliseconds.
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
pub async fn settle() {
    tokio::time::sleep(BACKOFF * 20).await;
}

/// Returns how many of `statuses` failed to switch to `system`.
#[must_use]
pub fn failed(statuses: &[Status], system: &System) -> usize {
    let failed = statuses.iter().filter(|status| status.system == *system);
    failed.filter(|status| status.result.is_err()).count()
}
