//! The test locket: kernels in one process, on tokio's paused clock, joined by a seeded wire in
//! memory, running fake programs, each with a store in memory.
//!
//! [`Locket`] builds hosts from one seed: their keys, the locket's key that signs the
//! declaration, and the randomness of the wire and of each component all derive from it, so a
//! test that runs on tokio's paused clock runs the same way each time. Each host's store holds
//! the components of the locket as a release, and each host is handed the signed declaration.
//!
//! # Examples
//!
//! ```
//! use kernel::test::Locket;
//! use locket::declaration::Line;
//! use locket::{Client as _, Import, Interface, Principal};
//!
//! # #[tokio::main(flavor = "current_thread", start_paused = true)]
//! # async fn main() -> locket::Result<()> {
//! let echo = |_: Principal, _: Import, request: Vec<u8>| async move { locket::Result::Ok(request) };
//! let client = Line { package: "acme:echo@1".into(), interface: Interface::Client };
//! let locket = Locket::builder()
//!     .seed(7)
//!     .host("one")
//!     .host("two")
//!     .native("echo", &["two"], "acme:echo@1", echo)
//!     .native("caller", &["one"], "acme:caller@1", echo)
//!     .imports("caller", client)
//!     .build()
//!     .await;
//! locket.running().await;
//!
//! let caller = locket.host("one").native("caller");
//! let response = caller.send_bytes("acme:echo@1", Interface::Client, b"hi".into());
//! assert_eq!(response.await?, b"hi");
//! # Ok(())
//! # }
//! ```

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::io;
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use identity::{Credential, EndpointId, Locket as Level, Names, Root, Seed};
use locket::declaration::{
    Component, Declaration, Grants, Host, Line, Platform, Signed, Source, Wasi, World,
};
use locket::kernel::State;
use locket::{Blob, Error, Hash, Interface, Result, native};
use rand::rngs::StdRng;
use rand::{RngExt as _, SeedableRng as _};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::inner::lock;
use crate::proc::{Command, Process};
use crate::wire::{Http, HttpRequest, HttpResponse, Inbound, Request, Stream};
use crate::{Clock, Directories, Handler, Kernel, Proc, Protocol, Wire, names, runtime};

/// The time the test locket's clocks begin at: 2026-01-01T00:00:00Z.
pub const EPOCH: Duration = Duration::from_secs(1_767_225_600);

/// The memory a component of the test locket holds, unless a test edits it: 256 MiB.
pub const MEMORY: u64 = 256 << 20;

/// The test locket's name.
pub const NAME: &str = "test";

/// The bytes a stream of the network holds in flight each way.
const STREAM: usize = 1 << 16;

/// The wire in memory between the kernels of one process: each request, and each stream,
/// delivered to the kernel of its endpoint, unless the network drops it.
///
/// Which are dropped, and how long each takes to arrive, derive from the network's seed.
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
    /// Returns a network that delivers everything at once, its randomness from `seed`.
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

    /// Partitions `a` from `b`: each request and stream between them is dropped.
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

    /// Drops each request and stream with probability `loss`.
    pub fn loss(&self, loss: f64) {
        lock(&self.0).loss = loss;
    }

    /// Delays each request and stream by a duration drawn from `delay`.
    pub fn delay(&self, delay: Range<Duration>) {
        lock(&self.0).delay = delay;
    }

    /// Returns the kernel of `to` once what `from` sends it arrives.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the network drops it.
    async fn reach(&self, from: EndpointId, to: EndpointId) -> Result<Inbound> {
        let (inbound, delay) = {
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
            (inbound, delay)
        };
        tokio::time::sleep(delay).await;
        Ok(inbound)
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

    fn listen(&self, inbound: Inbound, _: Vec<Vec<u8>>) {
        lock(&self.network.0).kernels.insert(self.id, inbound);
    }

    fn send(&self, peer: EndpointId, request: Request) -> BoxFuture<'static, Result<Vec<u8>>> {
        let (network, from) = (self.network.clone(), self.id);
        Box::pin(async move {
            let inbound = network.reach(from, peer).await?;
            inbound.request(from, request).await
        })
    }

    fn http(&self, peer: EndpointId, request: Http) -> BoxFuture<'static, Result<HttpResponse>> {
        let (network, from) = (self.network.clone(), self.id);
        Box::pin(async move {
            let inbound = network.reach(from, peer).await?;
            Ok(inbound.http(from, request).await)
        })
    }

    fn open(&self, peer: EndpointId, alpn: &[u8]) -> BoxFuture<'static, Result<Stream>> {
        let (network, from, alpn) = (self.network.clone(), self.id, alpn.to_vec());
        Box::pin(async move {
            let inbound = network.reach(from, peer).await?;
            let (opened, accepted) = Stream::pair(STREAM);
            tokio::spawn(async move { inbound.stream(from, &alpn, accepted).await });
            Ok(opened)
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

/// A native handler of a test locket: its component, its package and the handler.
struct Registered {
    component: String,
    package: String,
    handler: Arc<dyn Handler>,
}

/// A native protocol of a test locket: its component, its package, its ALPN and the protocol.
struct Served {
    component: String,
    package: String,
    alpn: Vec<u8>,
    protocol: Arc<dyn Protocol>,
}

/// An edit of a component's declaration.
type Edit = Box<dyn FnOnce(&mut Component) + Send>;

/// Builds a [`Locket`].
#[must_use]
pub struct Builder {
    seed: u64,
    hosts: Vec<String>,
    /// Each component, and the file of its WebAssembly; `None` for a native one.
    components: BTreeMap<String, (Component, Option<std::path::PathBuf>)>,
    handlers: Vec<Registered>,
    protocols: Vec<Served>,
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

    /// Adds the host `name`, which runs the native components `kernel` and `blob`.
    pub fn host(mut self, name: &str) -> Builder {
        self.hosts.push(name.to_owned());
        self
    }

    /// Adds the component `name`, whose WebAssembly is the file at `wasm`, on `hosts`.
    ///
    /// Its world is the lines its imports and exports name; it has no grants and holds
    /// [`MEMORY`].
    pub fn component(
        mut self,
        name: &str,
        wasm: impl Into<std::path::PathBuf>,
        hosts: &[&str],
    ) -> Builder {
        let component = component(Source::Native, World::default(), hosts);
        self.components
            .insert(name.to_owned(), (component, Some(wasm.into())));
        self
    }

    /// Adds the native component `name` on `hosts`, whose `handler` of `package` is `handler`,
    /// or adds the handler to the native component `name` where it is added.
    pub fn native(
        mut self,
        name: &str,
        hosts: &[&str],
        package: &str,
        handler: impl Handler,
    ) -> Builder {
        self.handles(name, hosts, package);
        self.handlers.push(Registered {
            component: name.to_owned(),
            package: package.to_owned(),
            handler: Arc::new(handler),
        });
        self
    }

    /// Adds the native component `name` on `hosts`, which serves `protocol` on the ALPN `alpn`
    /// as the `handler` of `package`, or adds the protocol to the native component `name` where
    /// it is added.
    pub fn serve(
        mut self,
        name: &str,
        hosts: &[&str],
        package: &str,
        alpn: &[u8],
        protocol: impl Protocol,
    ) -> Builder {
        self.handles(name, hosts, package);
        self.protocols.push(Served {
            component: name.to_owned(),
            package: package.to_owned(),
            alpn: alpn.to_vec(),
            protocol: Arc::new(protocol),
        });
        self
    }

    /// Adds the native component `name` on `hosts` where it is not added, and the `handler` of
    /// `package` to its world.
    fn handles(&mut self, name: &str, hosts: &[&str], package: &str) {
        let line = Line {
            package: package.to_owned(),
            interface: Interface::Handler,
        };
        let (component, _) = self
            .components
            .entry(name.to_owned())
            .or_insert_with(|| (component(Source::Native, World::default(), hosts), None));
        component.world.lines.push(line);
    }

    /// Adds `line` to the world of the component `name`.
    pub fn imports(self, name: &str, line: Line) -> Builder {
        self.edit(name, move |component| component.world.lines.push(line))
    }

    /// Edits the declaration of the component `name`: its world, grants, settings, names,
    /// memory.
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

    /// Starts the hosts, each with the components of WebAssembly as its release, and hands
    /// each the declaration, signed.
    ///
    /// # Panics
    ///
    /// Panics where a component's file does not read or compile, or a host does not start or
    /// refuses the declaration.
    pub async fn build(self) -> Locket {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let root = root(self.seed);
        let locket: identity::Name = NAME.parse().expect("the locket's name is a name");
        let network = Network::new(self.seed);
        let mut declaration = Declaration {
            locket: NAME.to_owned(),
            serial: 1,
            hosts: BTreeMap::new(),
            components: BTreeMap::new(),
            issuer: None,
        };
        let hosts: Vec<&str> = self.hosts.iter().map(String::as_str).collect();
        for (name, world) in [(native::KERNEL, native::kernel()), (native::BLOB, native::blob())] {
            let component = component(Source::Native, world, &hosts);
            declaration.components.insert(name.to_owned(), component);
        }
        let release = directory.path().join("release");
        let mut compiled = Vec::new();
        for (name, (mut component, wasm)) in self.components {
            if let Some(path) = wasm {
                let bytes = std::fs::read(&path)
                    .unwrap_or_else(|error| panic!("`{}` does not read: {error}", path.display()));
                let hash = Hash::of(&bytes);
                let wasm = runtime::compile(hash, bytes.clone().into()).await;
                let wasm = wasm.unwrap_or_else(|error| {
                    panic!("`{}` does not compile: {error:#}", path.display())
                });
                component.world = world(&wasm);
                component.source = Source::Blob(Blob {
                    hash,
                    size: bytes.len() as u64,
                    media_type: "application/wasm".to_owned(),
                });
                let file = release.join(&name);
                std::fs::create_dir_all(&file).expect("the release directory is created");
                std::fs::write(file.join("component.wasm"), bytes).expect("the release is written");
                compiled.push(wasm);
            }
            declaration.components.insert(name, component);
        }
        std::fs::create_dir_all(&release).expect("the release directory is created");
        for (name, edit) in self.edits {
            let component = declaration.components.get_mut(&name);
            edit(component.unwrap_or_else(|| panic!("no component `{name}` to edit")));
        }
        let mut credentials = Vec::new();
        for name in &self.hosts {
            let host: identity::Name = name.parse().expect("a host's name is a name");
            let names = Names {
                locket: locket.clone(),
                host,
            };
            let credential = Credential::new(&root, names, None);
            let host = Host {
                id: *credential.seed().id().as_bytes(),
                platform: Platform::X86_64Linux,
                system: None,
                machine: None,
            };
            declaration.hosts.insert(name.clone(), host);
            credentials.push((name.clone(), credential));
        }
        let mut kernels = BTreeMap::new();
        for (name, credential) in credentials {
            let wire = network.wire(EndpointId::from(credential.seed().id()));
            let directories = directories(directory.path(), &name);
            let mut kernel = Kernel::host(credential, wire, directories);
            for served in &self.protocols {
                if declaration.components[&served.component].hosts.contains(&name) {
                    let protocol = served.protocol.clone();
                    let protocol = move |principal, stream| protocol.serve(principal, stream);
                    kernel = kernel.serve(&served.component, &served.package, &served.alpn, protocol);
                }
            }
            let kernel = kernel
                .memory()
                .release(&release)
                .proc(self.programs.clone())
                .clock(Paused::new(EPOCH))
                .seed(self.seed)
                .start()
                .await
                .unwrap_or_else(|error| panic!("`{name}` does not start: {error}"));
            kernels.insert(name, kernel);
        }
        for registered in self.handlers {
            let placed = &declaration.components[&registered.component].hosts;
            for kernel in placed.iter().filter_map(|host| kernels.get(host)) {
                let handler = registered.handler.clone();
                let handler = move |principal, import, request| {
                    handler.handle(principal, import, request)
                };
                kernel.register(&registered.component, &registered.package, handler);
            }
        }
        let locket = Locket {
            network,
            root,
            hosts: kernels,
            declaration,
            compiled,
            directory,
        };
        locket.declare(&locket.declaration);
        locket
    }
}

/// Returns the root seed of the test locket of `seed`.
fn root(seed: u64) -> Seed<Root> {
    let bytes = blake3::derive_key("locket 2026-12-08 test root seed", &seed.to_le_bytes());
    Seed::from_hex(&hex::encode(bytes)).expect("64 hex characters are a seed")
}

/// Returns the directories of the host `name` under `directory`, created.
fn directories(directory: &Path, name: &str) -> Directories {
    let directories = Directories {
        root: directory.join(name).join("root"),
        state: directory.join(name).join("state"),
    };
    for path in [&directories.root, &directories.state] {
        std::fs::create_dir_all(path).expect("the kernel's directories are created");
    }
    directories
}

/// Returns a component of `source` on `hosts` with the world `world`, no grants and [`MEMORY`].
fn component(source: Source, world: World, hosts: &[&str]) -> Component {
    Component {
        source,
        world,
        hosts: hosts.iter().map(|&host| host.to_owned()).collect(),
        names: Vec::new(),
        access: Vec::new(),
        settings: BTreeMap::new(),
        grants: Grants::default(),
        memory: MEMORY,
    }
}

/// Returns the world of `component`: its exports `handler` and its imports of the other four,
/// the interfaces of WASI the declaration routes, `locket:proc` and `locket:blob`.
fn world(component: &wasmtime::component::Component) -> World {
    let ty = component.component_type();
    let engine = runtime::engine();
    let mut world = World::default();
    for (name, _) in ty.imports(engine) {
        if let Ok(line) = Line::from_name(name)
            && line.interface != Interface::Handler
        {
            world.lines.push(line);
        } else if names::is(name, "wasi:http/handler") {
            world.wasi.insert(Wasi::HttpHandlerImport);
        } else if names::is(name, "locket:proc/proc") {
            world.proc = true;
        } else if names::is(name, "locket:blob/store") {
            world.blob = true;
        }
    }
    for (name, _) in ty.exports(engine) {
        if let Ok(line) = Line::from_name(name)
            && line.interface == Interface::Handler
        {
            world.lines.push(line);
        } else if names::is(name, "wasi:http/handler") {
            world.wasi.insert(Wasi::HttpHandler);
        } else if names::is(name, "wasi:cli/run") {
            world.wasi.insert(Wasi::CliRun);
        }
    }
    world.lines.sort();
    world.lines.dedup();
    world
}

/// Hosts, in one process.
pub struct Locket {
    network: Network,
    root: Seed<Root>,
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
            handlers: Vec::new(),
            protocols: Vec::new(),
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

    /// Returns the root seed every key of the locket derives from.
    pub fn root(&self) -> &Seed<Root> {
        &self.root
    }

    /// Returns the network between the kernels.
    pub fn network(&self) -> &Network {
        &self.network
    }

    /// Returns the declaration the locket was built with.
    pub fn declaration(&self) -> &Declaration {
        &self.declaration
    }

    /// Returns the directories of the host `name`.
    pub fn directories(&self, name: &str) -> Directories {
        directories(self.directory.path(), name)
    }

    /// Returns `declaration` signed by the locket's key.
    pub fn sign(&self, declaration: &Declaration) -> Signed {
        let locket: identity::Name = NAME.parse().expect("the locket's name is a name");
        let key: Seed<Level> = self.root.child(&locket);
        let declaration = locket::encode(declaration);
        let signature = key.sign(&declaration).to_bytes().to_vec();
        Signed {
            declaration,
            signature,
        }
    }

    /// Hands each host `declaration`, signed.
    ///
    /// # Panics
    ///
    /// Panics where a host refuses it.
    pub fn declare(&self, declaration: &Declaration) {
        let signed = self.sign(declaration);
        for (name, kernel) in &self.hosts {
            if let Err(error) = kernel.declare(signed.clone()) {
                panic!("`{name}` refused the declaration: {error}");
            }
        }
    }

    /// Sends `request` through the imported `wasi:http/handler` of a component on the host
    /// `host`: to the component that serves its authority's name, from the person its bearer
    /// token names. A component served on another host answers where `host` is on the
    /// declaration's edge.
    ///
    /// # Panics
    ///
    /// Panics where the locket has no such host.
    pub async fn http(&self, host: &str, request: HttpRequest) -> HttpResponse {
        let kernel = &self.host(host).0.0;
        match kernel.route_http(native::LOCKET, request).await {
            Ok(response) => response,
            Err(error) => crate::web::status(match error {
                wasmtime_wasi_http::Error::DestinationNotFound => http::StatusCode::NOT_FOUND,
                wasmtime_wasi_http::Error::HttpRequestUriInvalid => http::StatusCode::BAD_REQUEST,
                _ => http::StatusCode::BAD_GATEWAY,
            }),
        }
    }

    /// Waits until every component of every host runs.
    ///
    /// # Panics
    ///
    /// Panics where one has not run after an hour of tokio's time.
    pub async fn running(&self) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60 * 60);
        loop {
            let statuses: Vec<_> = self.hosts.values().map(Kernel::status).collect();
            let waiting: Vec<_> = statuses
                .iter()
                .flat_map(|status| {
                    let host = &status.host;
                    let waiting = status.components.iter();
                    waiting.filter(|(_, state)| **state != State::Running)
                        .map(move |(name, state)| (host, name, state))
                })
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
