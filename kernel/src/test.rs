//! The test locket: kernels in one process, on tokio's paused clock, joined by a seeded wire in
//! memory, running fake programs.
//!
//! [`Locket`] builds hosts and an operator from one seed: their keys, the declaration, and the
//! randomness of the wire and of each component all derive from it, so a test that runs on
//! tokio's paused clock runs the same way each time.
//!
//! # Examples
//!
//! ```
//! use kernel::test::Locket;
//! use locket::declaration::Hosts;
//! use locket::kernel::{NAME, Request, Response};
//! use locket::{Client as _, Interface, Principal};
//!
//! # #[tokio::main(flavor = "current_thread", start_paused = true)]
//! # async fn main() -> locket::Result<()> {
//! let echo = |_: Principal, request: Vec<u8>| async move { locket::Result::Ok(request) };
//! let locket = Locket::builder()
//!     .seed(7)
//!     .host("one")
//!     .native("echo", Hosts::Named(vec!["one".into()]), "acme:echo@1", echo)
//!     .build()
//!     .await;
//! locket.running().await;
//!
//! let response = locket.operator().send_bytes("acme:echo@1", Interface::Client, b"hi".into());
//! assert_eq!(response.await?, b"hi");
//!
//! let status = locket.operator().send_to(NAME, Some("one"), &Request::Status).await?;
//! let Response::Status(status) = status else { panic!("a status") };
//! assert_eq!(status.components[0].name, "echo");
//! # Ok(())
//! # }
//! ```

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use identity::{Credential, EndpointId, Names, Root, SecretKey, Seed};
use locket::declaration::{Component, Declaration, Grants, Host, Hosts, Line, Platform, Source};
use locket::kernel::State;
use locket::{Blob, Error, Hash, Interface, Principal, Result};
use rand::rngs::StdRng;
use rand::{RngExt as _, SeedableRng as _};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::inner::lock;
use crate::proc::{Command, Process};
use crate::wire::{Http, HttpResponse, Inbound, Request};
use crate::{Clock, Directories, Handler, Kernel, Proc, Wire, names, runtime};

/// The time the test locket's clocks begin at: 2026-01-01T00:00:00Z.
pub const EPOCH: Duration = Duration::from_secs(1_767_225_600);

/// The memory a component of the test locket holds, unless a test edits it: 256 MiB.
pub const MEMORY: u64 = 256 << 20;

/// The test locket's name.
pub const NAME: &str = "test";

/// The wire in memory between the kernels of one process: each request delivered to the
/// kernel of its endpoint, unless the network drops it.
///
/// Which requests are dropped, and how long each takes, derive from the network's seed.
#[derive(Clone)]
pub struct Network(Arc<Mutex<Links>>);

/// The state of a [`Network`].
struct Links {
    random: StdRng,
    kernels: HashMap<EndpointId, Inbound>,
    /// The pairs of endpoints that reach each other not, in both orders.
    partitions: HashSet<(EndpointId, EndpointId)>,
    /// The probability that a request is dropped.
    loss: f64,
    /// The range a request's delay is drawn from.
    delay: Range<Duration>,
}

impl fmt::Debug for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let links = lock(&self.0);
        f.debug_struct("Network")
            .field("partitions", &links.partitions)
            .field("loss", &links.loss)
            .field("delay", &links.delay)
            .finish_non_exhaustive()
    }
}

impl Network {
    /// Returns a network that delivers every request at once, its randomness from `seed`.
    pub fn new(seed: u64) -> Network {
        Network(Arc::new(Mutex::new(Links {
            random: StdRng::seed_from_u64(seed),
            kernels: HashMap::new(),
            partitions: HashSet::new(),
            loss: 0.0,
            delay: Duration::ZERO..Duration::ZERO,
        })))
    }

    /// Returns the wire of the endpoint `id`.
    pub fn wire(&self, id: EndpointId) -> Memory {
        Memory {
            id,
            network: self.clone(),
        }
    }

    /// Partitions `a` from `b`: each request between them is dropped.
    pub fn partition(&self, a: EndpointId, b: EndpointId) {
        let mut links = lock(&self.0);
        links.partitions.insert((a, b));
        links.partitions.insert((b, a));
    }

    /// Heals the partition between `a` and `b`.
    pub fn heal(&self, a: EndpointId, b: EndpointId) {
        let mut links = lock(&self.0);
        links.partitions.remove(&(a, b));
        links.partitions.remove(&(b, a));
    }

    /// Drops each request with probability `loss`.
    pub fn loss(&self, loss: f64) {
        lock(&self.0).loss = loss;
    }

    /// Delays each request by a duration drawn from `delay`.
    pub fn delay(&self, delay: Range<Duration>) {
        lock(&self.0).delay = delay;
    }

    /// Returns the kernel of `to`, and the delay of a request to it from `from`.
    fn route(&self, from: EndpointId, to: EndpointId) -> Result<(Inbound, Duration)> {
        let mut links = lock(&self.0);
        let unreachable = || Error::Retry(format!("`{to}` is unreachable"));
        let loss = links.loss;
        if links.partitions.contains(&(from, to)) || links.random.random_bool(loss) {
            return Err(unreachable());
        }
        let delay = if links.delay.is_empty() {
            links.delay.start
        } else {
            let range = links.delay.clone();
            links.random.random_range(range)
        };
        let inbound = links.kernels.get(&to).cloned().ok_or_else(unreachable)?;
        Ok((inbound, delay))
    }
}

/// An endpoint's wire on a [`Network`].
#[derive(Debug, Clone)]
pub struct Memory {
    id: EndpointId,
    network: Network,
}

impl Wire for Memory {
    fn id(&self) -> EndpointId {
        self.id
    }

    fn listen(&self, inbound: Inbound) {
        lock(&self.network.0).kernels.insert(self.id, inbound);
    }

    fn send(&self, peer: EndpointId, request: Request) -> BoxFuture<'static, Result<Vec<u8>>> {
        let (network, from) = (self.network.clone(), self.id);
        Box::pin(async move {
            let (inbound, delay) = network.route(from, peer)?;
            tokio::time::sleep(delay).await;
            inbound.request(from, request).await
        })
    }

    fn http(&self, peer: EndpointId, request: Http) -> BoxFuture<'static, Result<HttpResponse>> {
        let (network, from) = (self.network.clone(), self.id);
        Box::pin(async move {
            let (inbound, delay) = network.route(from, peer)?;
            tokio::time::sleep(delay).await;
            Ok(inbound.http(from, request).await)
        })
    }
}

/// A clock of tokio's time, paused in a test: the wall clock begins at `epoch`.
#[derive(Debug, Clone, Copy)]
pub struct Paused {
    epoch: Duration,
    start: tokio::time::Instant,
}

impl Paused {
    /// Returns the clock, its wall clock at `epoch` since the Unix epoch now.
    pub fn new(epoch: Duration) -> Paused {
        Paused {
            epoch,
            start: tokio::time::Instant::now(),
        }
    }
}

impl Clock for Paused {
    fn now(&self) -> Duration {
        self.epoch + self.start.elapsed()
    }

    fn monotonic(&self) -> Duration {
        self.start.elapsed()
    }
}

/// What a fake program writes and the status it exits with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    /// Its standard output.
    pub stdout: Vec<u8>,
    /// Its standard error.
    pub stderr: Vec<u8>,
    /// Its exit status.
    pub status: i32,
}

/// A fake program: from the command and the whole of its standard input, its output.
type Program = Arc<dyn Fn(Command, Vec<u8>) -> BoxFuture<'static, Output> + Send + Sync>;

/// A table of fake programs by name, in place of the host's.
#[derive(Clone, Default)]
pub struct Programs(Arc<Mutex<HashMap<String, Program>>>);

impl fmt::Debug for Programs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(lock(&self.0).keys()).finish()
    }
}

impl Programs {
    /// Runs `program` for the program `name`: it reads the whole of its standard input, then
    /// writes its output.
    pub fn insert<F, R>(&self, name: &str, program: F)
    where
        F: Fn(Command, Vec<u8>) -> R + Send + Sync + 'static,
        R: Future<Output = Output> + Send + 'static,
    {
        let program: Program = Arc::new(move |command, stdin| Box::pin(program(command, stdin)));
        lock(&self.0).insert(name.to_owned(), program);
    }
}

impl Proc for Programs {
    fn spawn(&self, command: Command) -> io::Result<Process> {
        let program = lock(&self.0).get(&command.program).cloned();
        let program = program.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let (stdin, mut input) = tokio::io::duplex(1 << 16);
        let (mut output, stdout) = tokio::io::duplex(1 << 16);
        let (mut error, stderr) = tokio::io::duplex(1 << 16);
        let ran = tokio::spawn(async move {
            let mut read = Vec::new();
            input.read_to_end(&mut read).await?;
            let ran = program(command, read).await;
            let (out, err) =
                tokio::join!(output.write_all(&ran.stdout), error.write_all(&ran.stderr));
            out?;
            err?;
            io::Result::Ok(ran.status)
        });
        Ok(Process {
            stdin: Box::pin(stdin),
            stdout: Box::pin(stdout),
            stderr: Box::pin(stderr),
            status: Box::pin(async move { ran.await.map_err(io::Error::other)? }),
        })
    }
}

/// A component of a test locket, as the builder states it.
struct Planned {
    component: Component,
    /// Its WebAssembly; `None` for a component a native handler serves.
    wasm: Option<PathBuf>,
}

/// A native handler of a test locket: its component, its package and the handler.
struct Native {
    component: String,
    package: String,
    handler: Arc<dyn Handler>,
}

/// An edit of a component's declaration.
type Edit = Box<dyn FnOnce(&mut Component) + Send>;

/// Builds a [`Locket`].
#[must_use]
pub struct Builder {
    seed: u64,
    hosts: Vec<String>,
    components: BTreeMap<String, Planned>,
    natives: Vec<Native>,
    edits: Vec<(String, Edit)>,
    programs: Programs,
}

impl fmt::Debug for Builder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Builder")
            .field("seed", &self.seed)
            .field("hosts", &self.hosts)
            .field("components", &self.components.keys().collect::<Vec<_>>())
            .field("programs", &self.programs)
            .finish_non_exhaustive()
    }
}

impl Builder {
    /// Derives every key and all randomness from `seed`; 0 where unset.
    pub fn seed(mut self, seed: u64) -> Builder {
        self.seed = seed;
        self
    }

    /// Adds the host `name`.
    pub fn host(mut self, name: &str) -> Builder {
        self.hosts.push(name.to_owned());
        self
    }

    /// Adds the component `name`, whose WebAssembly is the file at `wasm`, on `hosts`.
    ///
    /// Its world is the lines its imports and exports name; it has no grants and holds
    /// [`MEMORY`].
    pub fn component(mut self, name: &str, wasm: impl Into<PathBuf>, hosts: Hosts) -> Builder {
        let planned = Planned {
            component: component(Vec::new(), hosts),
            wasm: Some(wasm.into()),
        };
        self.components.insert(name.to_owned(), planned);
        self
    }

    /// Adds the component `name` on `hosts`, whose export `handler` of `package` is `handler`.
    pub fn native(
        mut self,
        name: &str,
        hosts: Hosts,
        package: &str,
        handler: impl Handler,
    ) -> Builder {
        let line = Line {
            package: package.to_owned(),
            interface: Interface::Handler,
        };
        let planned = Planned {
            component: component(vec![line], hosts),
            wasm: None,
        };
        self.components.insert(name.to_owned(), planned);
        self.natives.push(Native {
            component: name.to_owned(),
            package: package.to_owned(),
            handler: Arc::new(handler),
        });
        self
    }

    /// Edits the declaration of the component `name`: its grants, settings, names, memory.
    pub fn edit(
        mut self,
        name: &str,
        edit: impl FnOnce(&mut Component) + Send + 'static,
    ) -> Builder {
        self.edits.push((name.to_owned(), Box::new(edit)));
        self
    }

    /// Runs `program` for the program `name` on every host.
    pub fn program<F, R>(self, name: &str, program: F) -> Builder
    where
        F: Fn(Command, Vec<u8>) -> R + Send + Sync + 'static,
        R: Future<Output = Output> + Send + 'static,
    {
        self.programs.insert(name, program);
        self
    }

    /// Starts the hosts and the operator, and has the operator hand each host the declaration.
    ///
    /// # Panics
    ///
    /// Panics where a component's file does not read or compile, or a host refuses the
    /// declaration.
    pub async fn build(self) -> Locket {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let root = root(self.seed);
        let locket: identity::Name = NAME.parse().expect("the locket's name is a name");
        let network = Network::new(self.seed);
        let mut declaration = Declaration {
            locket: NAME.to_owned(),
            hosts: BTreeMap::new(),
            components: BTreeMap::new(),
            issuers: Vec::new(),
        };
        let mut wasm = Vec::new();
        let mut compiled = Vec::new();
        for (name, mut planned) in self.components {
            if let Some(path) = &planned.wasm {
                let bytes = std::fs::read(path)
                    .unwrap_or_else(|error| panic!("`{}` does not read: {error}", path.display()));
                let hash = Hash::of(&bytes);
                let component =
                    runtime::compile(hash, bytes.clone())
                        .await
                        .unwrap_or_else(|error| {
                            panic!("`{}` does not compile: {error:#}", path.display())
                        });
                planned.component.world = world(&component);
                planned.component.source = Source::Blob(Blob {
                    hash,
                    size: bytes.len() as u64,
                    media_type: "application/wasm".to_owned(),
                });
                compiled.push(component);
                wasm.push((hash, bytes));
            }
            declaration.components.insert(name, planned.component);
        }
        for (name, edit) in self.edits {
            let component = declaration.components.get_mut(&name);
            edit(component.unwrap_or_else(|| panic!("no component `{name}` to edit")));
        }
        let start = |kernel: crate::Builder| {
            kernel
                .proc(self.programs.clone())
                .clock(Paused::new(EPOCH))
                .seed(self.seed)
                .start()
        };
        let mut hosts = BTreeMap::new();
        for name in &self.hosts {
            let host: identity::Name = name.parse().expect("a host's name is a name");
            let names = Names {
                locket: locket.clone(),
                host,
            };
            let credential = Credential::new(&root, names, &[], None);
            let id = credential.seed().id();
            declaration.hosts.insert(
                name.clone(),
                Host {
                    id: *id.as_bytes(),
                    platform: Platform::X86_64Linux,
                    system: None,
                    machine: None,
                },
            );
            let directories = directories(directory.path(), name);
            for (hash, bytes) in &wasm {
                let path = directories
                    .cache
                    .join("components")
                    .join(format!("{hash}.wasm"));
                std::fs::write(path, bytes).expect("the cache directory is written");
            }
            let wire = network.wire(EndpointId::from(id));
            hosts.insert(
                name.clone(),
                start(Kernel::host(credential, wire, directories)),
            );
        }
        let key = blake3::derive_key(
            "locket 2026-12-08 test operator key",
            &self.seed.to_le_bytes(),
        );
        let wire = network.wire(SecretKey::from_bytes(&key).public());
        let directories = directories(directory.path(), "operator");
        let operator = start(Kernel::operator(root.child(&locket), wire, directories));
        for native in self.natives {
            let hosts = match &declaration.components[&native.component].hosts {
                Hosts::Named(named) => named.iter().filter_map(|host| hosts.get(host)).collect(),
                Hosts::Operator => vec![&operator],
            };
            for kernel in hosts {
                let handler = native.handler.clone();
                let handler = move |principal: Principal, request: Vec<u8>| {
                    handler.handle(principal, request)
                };
                kernel.register(&native.component, &native.package, handler);
            }
        }
        let locket = Locket {
            network,
            operator,
            hosts,
            declaration,
            compiled,
            directory,
        };
        locket.declare(locket.declaration.clone()).await;
        locket
    }
}

/// Returns the root seed of the test locket of `seed`.
fn root(seed: u64) -> Seed<Root> {
    let bytes = blake3::derive_key("locket 2026-12-08 test root seed", &seed.to_le_bytes());
    Seed::from_hex(&hex::encode(bytes)).expect("64 hex characters are a seed")
}

/// Returns the directories of the kernel `name` under `directory`, created.
fn directories(directory: &Path, name: &str) -> Directories {
    let directories = Directories {
        root: directory.join(name).join("root"),
        state: directory.join(name).join("state"),
        cache: directory.join(name).join("cache"),
    };
    for path in [
        &directories.root,
        &directories.state,
        &directories.cache.join("components"),
    ] {
        std::fs::create_dir_all(path).expect("the kernel's directories are created");
    }
    directories
}

/// Returns a component on `hosts` with the world `world`, no grants and [`MEMORY`].
fn component(world: Vec<Line>, hosts: Hosts) -> Component {
    let empty = Blob {
        hash: Hash::of(&[]),
        size: 0,
        media_type: "application/wasm".to_owned(),
    };
    Component {
        source: Source::Blob(empty),
        world,
        hosts,
        names: Vec::new(),
        access: Vec::new(),
        settings: BTreeMap::new(),
        grants: Grants::default(),
        memory: MEMORY,
    }
}

/// Returns the lines of `component`'s world outside WASI: its exports `handler` and its
/// imports of the other four.
fn world(component: &wasmtime::component::Component) -> Vec<Line> {
    let ty = component.component_type();
    let engine = runtime::engine();
    let imports = ty.imports(engine).filter_map(|(name, _)| names::line(name));
    let exports = ty.exports(engine).filter_map(|(name, _)| names::line(name));
    let imports = imports.filter(|(_, interface)| *interface != Interface::Handler);
    let exports = exports.filter(|(_, interface)| *interface == Interface::Handler);
    let mut world: Vec<Line> = imports
        .chain(exports)
        .map(|(package, interface)| Line { package, interface })
        .collect();
    world.sort();
    world.dedup();
    world
}

/// Hosts and an operator, in one process.
pub struct Locket {
    network: Network,
    operator: Kernel,
    hosts: BTreeMap<String, Kernel>,
    declaration: Declaration,
    /// The components compiled, held while the locket runs them.
    compiled: Vec<Arc<wasmtime::component::Component>>,
    directory: tempfile::TempDir,
}

impl fmt::Debug for Locket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Locket")
            .field("hosts", &self.hosts.keys().collect::<Vec<_>>())
            .field("components", &self.compiled.len())
            .field("directory", &self.directory.path())
            .finish_non_exhaustive()
    }
}

impl Locket {
    /// Returns the builder of a locket of no hosts.
    pub fn builder() -> Builder {
        Builder {
            seed: 0,
            hosts: Vec::new(),
            components: BTreeMap::new(),
            natives: Vec::new(),
            edits: Vec::new(),
            programs: Programs::default(),
        }
    }

    /// Returns the kernel of the host `name`.
    ///
    /// # Panics
    ///
    /// Panics where the locket has no such host.
    pub fn host(&self, name: &str) -> &Kernel {
        self.hosts
            .get(name)
            .unwrap_or_else(|| panic!("no host `{name}`"))
    }

    /// Returns the operator's kernel.
    pub fn operator(&self) -> &Kernel {
        &self.operator
    }

    /// Returns the network between the kernels.
    pub fn network(&self) -> &Network {
        &self.network
    }

    /// Returns the declaration the locket was built with.
    pub fn declaration(&self) -> &Declaration {
        &self.declaration
    }

    /// Returns the directories of the host `name`, or of the operator for `operator`.
    pub fn directories(&self, name: &str) -> Directories {
        directories(self.directory.path(), name)
    }

    /// Has the operator apply `declaration` and hand it to each host.
    ///
    /// # Panics
    ///
    /// Panics where a host does not take it.
    pub async fn declare(&self, declaration: Declaration) {
        self.operator.declare(declaration.clone());
        let request = locket::kernel::Request::Declare(Box::new(declaration));
        for host in self.hosts.keys() {
            let declared = self
                .operator
                .send_to(locket::kernel::NAME, Some(host), &request)
                .await;
            if let Err(error) = declared {
                panic!("`{host}` refused the declaration: {error}");
            }
        }
    }

    /// Waits until every component of every kernel runs.
    ///
    /// # Panics
    ///
    /// Panics where one has not run after an hour of tokio's time.
    pub async fn running(&self) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60 * 60);
        loop {
            let kernels = self.hosts.values().chain([&self.operator]);
            let statuses: Vec<_> = kernels.map(Kernel::status).collect();
            let waiting: Vec<_> = statuses
                .iter()
                .flat_map(|status| &status.components)
                .filter(|component| component.state != State::Running)
                .collect();
            if waiting.is_empty() {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "components do not run: {waiting:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}
