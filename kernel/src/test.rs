//! The test locket: kernels in one process, joined by a network in memory or by iroh on
//! loopback, running fake programs.
//!
//! [`Locket`] builds hosts from one seed: their keys, the locket's key that signs the
//! declaration, and the randomness of the network and of each component all derive from it. Each
//! host is a [`Kernel`] as [`Builder::start`](crate::Builder::start) makes one, with `log`,
//! `blob` and `ssh`: `log`'s store under the host's state, `blob`'s in memory holding the
//! components of WebAssembly as the release, `ssh` running the fake programs. Each host but an
//! undeclared one is handed the signed declaration.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use identity::{Credential, EndpointId, Locket as Level, Names, Root, Seed};
use net::{Loopback, Network};
use runtime::{Command, Compiled, Handler, Native};
pub use runtime::{Output, Paused, Programs, Vendor};
use schema::blob::Object;
use schema::declaration::{Component, Declaration, Grants, Host, Platform, Signed, Source, World};
use schema::interface::HTTP_HANDLER;
use schema::kernel::State;
use schema::{Hash, Keep, Name, Topic, native};

use crate::{Directories, Kernel};

/// The time the test locket's clocks begin at: 2026-01-01T00:00:00Z.
pub const EPOCH: Duration = Duration::from_secs(1_767_225_600);

/// The memory a component of the test locket holds, unless a test edits it: 256 MiB.
pub const MEMORY: u64 = 256 << 20;

/// The test locket's name.
pub const NAME: Name = Name::from_static("test");

/// Adds a host's instance of a native component the test supplies to the host's runtime, given
/// the host.
type Make = Arc<dyn Fn(&str, runtime::Builder) -> runtime::Builder + Send + Sync>;

/// An edit of a component's declaration.
type Edit = Box<dyn FnOnce(&mut Component) + Send>;

/// Builds a [`Locket`].
#[must_use]
pub struct Builder {
    seed: u64,
    hosts: Vec<Name>,
    /// The hosts started without the declaration.
    undeclared: HashSet<Name>,
    /// Each component, and the file of its WebAssembly; `None` for a native one.
    components: BTreeMap<Name, (Component, Option<PathBuf>)>,
    /// What makes each native component the test supplies, in the order the test adds them.
    natives: Vec<(Name, Make)>,
    edits: Vec<(Name, Edit)>,
    programs: Programs,
    iroh: bool,
    /// The store hosts, in order.
    stores: Vec<Name>,
    /// The edges, in order.
    edges: Vec<Name>,
    /// The names each host's modules serve: each name's public ports, and the port of the host
    /// each reaches.
    networks: BTreeMap<Name, BTreeMap<String, BTreeMap<u16, u16>>>,
    /// The locket's relay, which each host's credential names.
    relay: Option<identity::RelayUrl>,
    /// The topics the test states beside locket's own, and what each keeps.
    topics: BTreeMap<Topic, Keep>,
    /// The stand-in for each vendor's host a component's `wasi:http/client` reaches.
    vendors: BTreeMap<String, Vendor>,
    /// The bytes free on the store of each host that states them; any other's are unbounded.
    free: BTreeMap<Name, u64>,
    /// How often each host's collector sweeps.
    collect: Duration,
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

    /// Adds the host `name`, which runs the native components every host runs.
    ///
    /// # Panics
    ///
    /// Panics where `name` is no [`Name`].
    pub fn host(mut self, name: &str) -> Builder {
        self.hosts.push(self::name(name));
        self
    }

    /// Adds the host `name` as [`Builder::host`] does, which [`Builder::build`] starts but does
    /// not hand the declaration: a host that waits for one.
    ///
    /// # Panics
    ///
    /// Panics where `name` is no [`Name`].
    pub fn undeclared(mut self, name: &str) -> Builder {
        self.undeclared.insert(self::name(name));
        self.host(name)
    }

    /// Adds the component `name`, whose WebAssembly is the file at `wasm`, on `hosts`. Its world
    /// is the interfaces it imports and exports; it has no grants and holds [`MEMORY`].
    ///
    /// # Panics
    ///
    /// Panics where `name` or a host is no [`Name`].
    pub fn component(mut self, name: &str, wasm: impl Into<PathBuf>, hosts: &[&str]) -> Builder {
        let component = component(Source::Native, World::default(), hosts);
        self.components
            .insert(self::name(name), (component, Some(wasm.into())));
        self
    }

    /// Adds the native component `make` makes for each of `hosts`, given the host and its
    /// runtime's kernel, whose world is `world`. One `schema` names holds the grants `schema`
    /// states for it.
    ///
    /// # Panics
    ///
    /// Panics where a host or the component's name is no [`Name`].
    pub fn native<N: Native>(
        self,
        hosts: &[&str],
        world: World,
        make: impl Fn(&str, runtime::Kernel) -> N + Send + Sync + 'static,
    ) -> Builder {
        let make: Make = Arc::new(move |host, builder| {
            let native = make(host, builder.kernel());
            builder.native(native)
        });
        self.placed(N::NAME, hosts, world, make)
    }

    /// Adds the native component `make` makes for each of `hosts`, given the host and its
    /// runtime's kernel, which handles its requests, as [`Builder::native`] does.
    ///
    /// # Panics
    ///
    /// As [`Builder::native`].
    pub fn handler<H: Handler>(
        self,
        hosts: &[&str],
        world: World,
        make: impl Fn(&str, runtime::Kernel) -> H + Send + Sync + 'static,
    ) -> Builder {
        let make: Make = Arc::new(move |host, builder| {
            let handler = make(host, builder.kernel());
            builder.handler(handler)
        });
        self.placed(H::NAME, hosts, world, make)
    }

    /// Places the native component `native`, whose world is `world`, on `hosts`, each made by
    /// `make`.
    fn placed(mut self, native: &str, hosts: &[&str], world: World, make: Make) -> Builder {
        let native = name(native);
        self.components.insert(
            native.clone(),
            (component(Source::Native, world, hosts), None),
        );
        self.natives.push((native, make));
        self
    }

    /// Edits the declaration of the component `name`: its world, grants, settings, names,
    /// memory.
    ///
    /// # Panics
    ///
    /// Panics where `name` is no [`Name`].
    pub fn edit(
        mut self,
        name: &str,
        edit: impl FnOnce(&mut Component) + Send + 'static,
    ) -> Builder {
        self.edits.push((self::name(name), Box::new(edit)));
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

    /// Joins the kernels by iroh endpoints on loopback in place of the network in memory.
    pub fn iroh(mut self) -> Builder {
        self.iroh = true;
        self
    }

    /// Makes `hosts`, in order, the store hosts; none where unset.
    ///
    /// # Panics
    ///
    /// Panics where a host is no [`Name`].
    pub fn stores(mut self, hosts: &[&str]) -> Builder {
        self.stores = hosts.iter().map(|&host| name(host)).collect();
        self
    }

    /// Makes `hosts`, in order, the edges; none where unset.
    ///
    /// # Panics
    ///
    /// Panics where a host is no [`Name`].
    pub fn edges(mut self, hosts: &[&str]) -> Builder {
        self.edges = hosts.iter().map(|&host| name(host)).collect();
        self
    }

    /// States that the modules of `host` serve the DNS name `served` on each public port of
    /// `ports`, each reaching the port of the host beside it.
    ///
    /// # Panics
    ///
    /// Panics where `host` is no [`Name`].
    pub fn network(mut self, host: &str, served: &str, ports: &[(u16, u16)]) -> Builder {
        let networks = self.networks.entry(name(host)).or_default();
        networks.insert(served.to_owned(), ports.iter().copied().collect());
        self
    }

    /// States the locket's relay at the DNS name `name`, which each host's credential names.
    ///
    /// # Panics
    ///
    /// Panics where `name` is no DNS name.
    pub fn relay(mut self, name: &str) -> Builder {
        let url = format!("https://{name}/").parse().expect("a relay's URL");
        self.relay = Some(url);
        self
    }

    /// Answers each request a component's `wasi:http/client` sends to `host`, which its grant
    /// allows, with `handler`: from the request, its body read whole, the response. A request to
    /// a host with no stand-in is refused, never sent to the network.
    pub fn vendor<F, R>(mut self, host: &str, handler: F) -> Builder
    where
        F: Fn(http::Request<Bytes>) -> R + Send + Sync + 'static,
        R: Future<Output = http::Response<Bytes>> + Send + 'static,
    {
        let vendor: Vendor = Arc::new(move |request| Box::pin(handler(request)));
        self.vendors.insert(host.to_owned(), vendor);
        self
    }

    /// States the topic `name`, a container's included, beside locket's own, keeping `keep`.
    ///
    /// # Panics
    ///
    /// Panics where `name` is no [`Topic`].
    pub fn topic(mut self, name: &str, keep: Keep) -> Builder {
        self.topics.insert(name.parse().expect("a topic"), keep);
        self
    }

    /// States `bytes` free on the store of `host`: a pull that needs more is refused.
    ///
    /// # Panics
    ///
    /// Panics where `host` is no [`Name`].
    pub fn free(mut self, host: &str, bytes: u64) -> Builder {
        self.free.insert(name(host), bytes);
        self
    }

    /// Sweeps each host's collector each `every`, in place of [`blob::COLLECT`].
    pub fn collect(mut self, every: Duration) -> Builder {
        self.collect = every;
        self
    }

    /// Starts the hosts, each with the components of WebAssembly as its release, and hands
    /// each but the undeclared ones the declaration, signed.
    ///
    /// # Panics
    ///
    /// Panics where a component's file does not read or compile, or a host does not start or
    /// refuses the declaration.
    pub async fn build(self) -> Locket {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let root = root(self.seed);
        let network = Network::new(self.seed);
        let loopback = Loopback::default();
        let mut declaration = Declaration {
            locket: NAME,
            serial: 1,
            hosts: BTreeMap::new(),
            stores: self.stores.clone(),
            edges: self.edges.clone(),
            components: BTreeMap::new(),
            topics: schema::keep().into_iter().chain(self.topics).collect(),
        };
        let hosts: Vec<&str> = self.hosts.iter().map(Name::as_str).collect();
        let own = [
            (native::KERNEL, native::kernel()),
            (native::PROC, native::proc()),
            (native::LOG, native::log()),
            (native::BLOB, native::blob()),
            (native::SSH, native::ssh()),
        ];
        for (native, world) in own {
            let component = component(Source::Native, world, &hosts);
            declaration.components.insert(name(native), component);
        }
        let release = directory.path().join("release");
        std::fs::create_dir_all(&release).expect("the release directory is created");
        let mut compiled = Vec::new();
        for (name, (mut component, wasm)) in self.components {
            if let Some(path) = wasm {
                let bytes = std::fs::read(&path)
                    .unwrap_or_else(|error| panic!("`{}` does not read: {error}", path.display()));
                let wasm = Compiled::new(Bytes::from(bytes.clone())).await;
                let wasm = wasm.unwrap_or_else(|error| {
                    panic!("`{}` does not compile: {error:#}", path.display())
                });
                component.world = wasm.world();
                component.source = Source::Blob(Object {
                    hash: Hash::of(&bytes),
                    size: bytes.len() as u64,
                });
                let file = release.join(name.as_str());
                std::fs::create_dir_all(&file).expect("the release directory is created");
                std::fs::write(file.join("component.wasm"), &bytes)
                    .expect("the release is written");
                compiled.push(wasm);
            }
            declaration.components.insert(name, component);
        }
        for (name, edit) in self.edits {
            let component = declaration.components.get_mut(&name);
            edit(component.unwrap_or_else(|| panic!("no component `{name}` to edit")));
        }
        let containers: Vec<Topic> = declaration.containers().into_iter().cloned().collect();
        for (name, _, grants) in native::components(&containers) {
            if let Some(native) = declaration.components.get_mut(&name) {
                native.grants = grants;
            }
        }
        let mut kernels = BTreeMap::new();
        for name in &self.hosts {
            let names = Names {
                locket: NAME,
                host: name.clone(),
            };
            let credential = Credential::new(&root, names, self.relay.clone());
            let host = Host {
                id: credential.seed().id(),
                platform: Platform::X86_64Linux,
                system: None,
                machine: None,
                network: self.networks.get(name).cloned().unwrap_or_default(),
            };
            declaration.hosts.insert(name.clone(), host);
            let directories = directories(directory.path(), name);
            granted(&declaration, name, &directories.root);
            let endpoint = if self.iroh {
                let key = credential.seed().endpoint_key();
                let endpoint = net::Endpoint::builder(key).loopback(&loopback).bind();
                endpoint.await.expect("the endpoint binds")
            } else {
                network.endpoint(EndpointId::from(credential.seed().id()))
            };
            let free = self.free.get(name).copied().unwrap_or(u64::MAX);
            let mut kernel = Kernel::host(credential, endpoint, directories)
                .release(&release)
                .proc(self.programs.clone())
                .clock(Paused::new(EPOCH))
                .room(blob::Room::Memory(free))
                .vendors(self.vendors.clone())
                .stderr();
            kernel.collect = self.collect;
            kernel.seed = Some(self.seed);
            for (native, make) in &self.natives {
                if declaration.components[native].runs_on(name) {
                    let (make, host) = (make.clone(), name.to_string());
                    kernel
                        .natives
                        .push(Box::new(move |builder| make(&host, builder)));
                }
            }
            let kernel = kernel
                .start()
                .await
                .unwrap_or_else(|error| panic!("`{name}` does not start: {error}"));
            kernels.insert(name.clone(), kernel);
        }
        let locket = Locket {
            network,
            loopback: self.iroh.then_some(loopback),
            root,
            hosts: kernels,
            declaration,
            compiled,
            programs: self.programs,
            vendors: self.vendors,
            seed: self.seed,
            release,
            directory,
        };
        let signed = locket.sign(&locket.declaration);
        for (name, kernel) in &locket.hosts {
            if self.undeclared.contains(name) {
                continue;
            }
            if let Err(error) = kernel.declare(signed.clone()) {
                panic!("`{name}` refused the declaration: {error}");
            }
        }
        locket
    }
}

/// Makes each path the `filesystem` grant of a component on the host `host` names, under the
/// host's `root`, as the kernel maps a granted path.
///
/// # Panics
///
/// Panics where a directory is not made.
fn granted(declaration: &Declaration, host: &str, root: &Path) {
    let placed = declaration.components.values();
    let placed = placed.filter(|component| component.runs_on(host));
    for path in placed.flat_map(|component| component.grants.filesystem.keys()) {
        let path = root.join(path.trim_start_matches('/'));
        std::fs::create_dir_all(&path)
            .unwrap_or_else(|error| panic!("`{}` is not made: {error}", path.display()));
    }
}

/// Returns the name `text`.
///
/// # Panics
///
/// Panics where `text` is no [`Name`].
fn name(text: &str) -> Name {
    text.parse().expect("a name")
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
        hosts: hosts.iter().map(|&host| name(host)).collect(),
        names: Vec::new(),
        settings: BTreeMap::new(),
        grants: Grants::default(),
        memory: MEMORY,
    }
}

/// Hosts, in one process.
pub struct Locket {
    network: Network,
    /// The endpoints on loopback the kernels are on, where they are on iroh.
    loopback: Option<Loopback>,
    root: Seed<Root>,
    hosts: BTreeMap<Name, Kernel>,
    declaration: Declaration,
    /// The components compiled, held while the locket runs them.
    compiled: Vec<Compiled>,
    programs: Programs,
    vendors: BTreeMap<String, Vendor>,
    seed: u64,
    /// The release the hosts hold: the components of WebAssembly.
    release: PathBuf,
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
            undeclared: HashSet::new(),
            components: BTreeMap::new(),
            natives: Vec::new(),
            edits: Vec::new(),
            programs: Programs::default(),
            iroh: false,
            stores: Vec::new(),
            edges: Vec::new(),
            networks: BTreeMap::new(),
            relay: None,
            topics: BTreeMap::new(),
            vendors: BTreeMap::new(),
            free: BTreeMap::new(),
            collect: blob::COLLECT,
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

    /// Returns `blob` of the host `name`.
    ///
    /// # Panics
    ///
    /// Panics where the locket has no such host.
    pub fn blob(&self, name: &str) -> &blob::Component {
        &self.host(name).natives.1
    }

    /// Returns `log` of the host `name`, as the kernel holds it.
    ///
    /// # Panics
    ///
    /// Panics where the locket has no such host.
    pub fn log(&self, name: &str) -> &log::Component {
        &self.host(name).natives.0
    }

    /// Returns the builder of an operator's kernel of the locket, running `components`, its
    /// files in `directories`: on the locket's network, under the locket's key, with the
    /// locket's programs, clock, vendors and release, its `blob` store in memory, its
    /// components' standard error written at once.
    ///
    /// # Panics
    ///
    /// Panics where the endpoint does not bind on loopback.
    pub async fn operator(
        &self,
        components: impl IntoIterator<Item = (Name, Component)>,
        directories: Directories,
    ) -> crate::Builder {
        let key: Seed<Level> = self.root.child(&NAME);
        let endpoint = match &self.loopback {
            Some(loopback) => {
                let endpoint = net::Endpoint::builder(key.endpoint_key()).loopback(loopback);
                endpoint.bind().await.expect("the endpoint binds")
            }
            None => self.network.endpoint(EndpointId::from(key.id())),
        };
        for path in [&directories.root, &directories.state] {
            std::fs::create_dir_all(path).expect("the operator's directories are created");
        }
        let mut builder = Kernel::operator(NAME, key, components, endpoint, directories)
            .release(&self.release)
            .proc(self.programs.clone())
            .clock(Paused::new(EPOCH))
            .room(blob::Room::Memory(u64::MAX))
            .vendors(self.vendors.clone())
            .stderr();
        builder.seed = Some(self.seed);
        builder
    }

    /// Returns the root seed every key of the locket derives from.
    pub fn root(&self) -> &Seed<Root> {
        &self.root
    }

    /// Returns the network in memory between the kernels.
    pub fn network(&self) -> &Network {
        &self.network
    }

    /// Returns the declaration the locket was built with.
    pub fn declaration(&self) -> &Declaration {
        &self.declaration
    }

    /// Returns the directories of the host `name`. A path a component's `filesystem` grant names
    /// is under `root`, made before the host's components start: `/data` is `root.join("data")`.
    pub fn directories(&self, name: &str) -> Directories {
        directories(self.directory.path(), name)
    }

    /// Returns `declaration` signed by the locket's key.
    pub fn sign(&self, declaration: &Declaration) -> Signed {
        let key: Seed<Level> = self.root.child(&NAME);
        Signed::sign(declaration, &key)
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

    /// Sends `request` as the component of the host `host` that imports `wasi:http/handler`
    /// does: to the component that serves its authority's name.
    ///
    /// # Panics
    ///
    /// Panics where the locket has no such host, or the declaration places no component that
    /// imports `wasi:http/handler` on it.
    pub async fn http(
        &self,
        host: &str,
        request: http::Request<wasmtime_wasi_http::WasiBody>,
    ) -> http::Response<wasmtime_wasi_http::WasiBody> {
        let edge = self.declaration.components.iter().find(|(_, component)| {
            let imports = &component.world.imports;
            component.runs_on(host) && imports.iter().any(|import| import == HTTP_HANDLER)
        });
        let (edge, _) = edge.unwrap_or_else(|| panic!("no component of `{host}` is at the edge"));
        self.http_from(host, edge, request).await
    }

    /// Sends `request` as the component `sender` of the host `host` sends it through its
    /// imported `wasi:http/handler`: to the component that serves its authority's name. Returns
    /// the response, or the status of a request that reaches none.
    ///
    /// # Panics
    ///
    /// Panics where the locket has no such host.
    pub async fn http_from(
        &self,
        host: &str,
        sender: &Name,
        request: http::Request<wasmtime_wasi_http::WasiBody>,
    ) -> http::Response<wasmtime_wasi_http::WasiBody> {
        let response = self.host(host).runtime.http(sender, request).await;
        response.expect("a started kernel runs")
    }

    /// Waits until every component of every host runs.
    ///
    /// # Panics
    ///
    /// Panics where one has not run after a minute of tokio's time.
    pub async fn running(&self) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let statuses: Vec<_> = self.hosts.values().map(Kernel::status).collect();
            let waiting: Vec<_> = statuses
                .iter()
                .flat_map(|status| {
                    let waiting = status.components.iter();
                    let waiting = waiting.filter(|(_, state)| **state != State::Running);
                    waiting.map(move |(name, state)| (&status.host, name, state))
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
