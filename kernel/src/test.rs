//! The test locket: kernels in one process, joined by a network in memory or by iroh on
//! loopback, running fake programs.
//!
//! [`Locket`] builds hosts from one seed: their keys, the locket's key that signs the
//! declaration, and the randomness of the network and of each component all derive from it. Each
//! host is a [`Kernel`] as [`Builder::start`](crate::Builder::start) makes one, with `log`,
//! `blob` and `ssh`: `log`'s store under the host's state, `blob`'s in memory, `ssh` running the
//! fake programs. A component of WebAssembly is of the locket's release, read by every kernel
//! from one directory, or an app, read from its store path under the root of each host it is
//! placed on ([`App`]). A principal is a native component declared with no code, which a test
//! names as the sender of [`Kernel::request`] ([`Builder::principal`]). Each host but an
//! undeclared one is handed the signed declaration.
//!
//! Beside the locket, a test takes fake programs ([`Programs`]), a clock of tokio's paused time
//! ([`Paused`]), and stand-ins for vendors' hosts ([`Vendor`]).
//!
//! A host is a machine: it stops, as one powered off, and starts again from its directories as
//! at boot; it is lost, and made again empty; a new one joins, as a machine a provider makes
//! ([`Hosts`]). A schedule of faults over the network and the machines, drawn from the seed,
//! runs while a test does ([`Faults`]). A run is determined by its seed as far as the test locket
//! controls it: the network's drops and delays, the faults, the programs, the vendors, and the
//! clock the components read.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use futures::future::BoxFuture;
use identity::{Credential, EndpointId, Locket as Level, Names, RelayUrl, Root, Seed};
use net::{Loopback, Network};
use rand::rngs::StdRng;
use rand::{RngExt as _, SeedableRng as _};
use schema::declaration::{
    Built, Component, Declaration, Grants, Host, Platform, Signed, Source, World,
};
use schema::interface::HTTP_HANDLER;
use schema::kernel::State;
use schema::nix::{Derivation, StorePath};
use schema::{Hash, Keep, Name, Topic, native};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio_util::task::AbortOnDropHandle;
use wasmtime::component::types::ComponentExtern;
use wasmtime_wasi::{HostMonotonicClock, HostWallClock};

pub use crate::web::Vendor;
use crate::{Command, Directories, Kernel, Proc, Process, Room, engine, link};

/// The time the test locket's clocks begin at: 2026-01-01T00:00:00Z.
pub const EPOCH: Duration = Duration::from_secs(1_767_225_600);

/// The memory a component of the test locket holds, unless a test edits it: 256 MiB.
pub const MEMORY: u64 = 256 << 20;

/// The test locket's name.
pub const NAME: Name = Name::from_static("test");

/// An edit of a component's declaration.
type Edit = Box<dyn FnOnce(&mut Component) + Send>;

/// The file of a component's WebAssembly in its directory: of the release, or of its store path.
const WASM: &str = "component.wasm";

/// The file of a component's WebAssembly the test names, and where the locket puts it.
enum Wasm {
    /// The release's: `<release>/<name>/component.wasm`.
    Release(PathBuf),
    /// An app's, in its store path on each host it is placed on.
    App(PathBuf),
}

/// A fake program whose state is each host's: from the host, the command and the whole of its
/// standard input, its output.
type HostProgram = Arc<dyn Fn(&str, Command, Vec<u8>) -> BoxFuture<'static, Output> + Send + Sync>;

/// Builds a [`Locket`].
#[must_use]
pub struct Builder {
    seed: u64,
    hosts: Vec<Name>,
    /// The hosts started without the declaration.
    undeclared: HashSet<Name>,
    /// Each component, and the file of its WebAssembly; `None` for a principal.
    components: BTreeMap<Name, (Component, Option<Wasm>)>,
    edits: Vec<(Name, Edit)>,
    programs: Programs,
    iroh: bool,
    /// The store hosts, in order.
    stores: Vec<Name>,
    /// The builders, in order.
    builders: Vec<Name>,
    /// The edges, in order.
    edges: Vec<Name>,
    /// The names each host's modules serve: each name's public ports, and the port of the host
    /// each reaches.
    networks: BTreeMap<Name, BTreeMap<String, BTreeMap<u16, u16>>>,
    /// The locket's relay, which each host's credential names.
    relay: Option<RelayUrl>,
    /// The topics the test states beside locket's own, and what each keeps.
    topics: BTreeMap<Topic, Keep>,
    /// The stand-in for each vendor's host a component's `wasi:http/client` reaches.
    vendors: BTreeMap<String, Vendor>,
    /// The bytes free on the store of each host that states them; any other's are unbounded.
    free: BTreeMap<Name, u64>,
    /// How often each host's collector sweeps.
    collect: Duration,
    /// The hosts, as machines, once the locket is built.
    machines: Hosts,
    /// The programs whose state is each host's, by name.
    host_programs: Vec<(String, HostProgram)>,
    /// The paths every host's image holds, made under its root as it starts.
    paths: Vec<String>,
    /// The files every host's image holds, each written under its root as it starts.
    files: Vec<(String, Vec<u8>)>,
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

    /// Adds the component `name` of the release, whose WebAssembly is the file at `wasm`, on
    /// `hosts`. Its world is the interfaces it imports and exports; it has no grants and holds
    /// [`MEMORY`].
    ///
    /// # Panics
    ///
    /// Panics where `name` or a host is no [`Name`].
    pub fn component(mut self, name: &str, wasm: impl Into<PathBuf>, hosts: &[&str]) -> Builder {
        let component = component(Source::Release, World::default(), hosts);
        let wasm = Wasm::Release(wasm.into());
        self.components
            .insert(self::name(name), (component, Some(wasm)));
        self
    }

    /// Adds the app `name`, whose WebAssembly is the file at `wasm`, on `hosts`: its source is
    /// its store path ([`App::read`]), which each of `hosts` holds from the start. Its world is
    /// the interfaces it imports and exports; it has no grants and holds [`MEMORY`].
    ///
    /// # Panics
    ///
    /// Panics where `name` or a host is no [`Name`].
    pub fn app(mut self, name: &str, wasm: impl Into<PathBuf>, hosts: &[&str]) -> Builder {
        let component = component(Source::Release, World::default(), hosts);
        let wasm = Wasm::App(wasm.into());
        self.components
            .insert(self::name(name), (component, Some(wasm)));
        self
    }

    /// Adds the principal `name` on `hosts`, whose world is `world`: a native component with no
    /// code, which a test names as the sender of [`Kernel::request`] on a host's kernel. It has
    /// no grants.
    ///
    /// # Panics
    ///
    /// Panics where `name` or a host is no [`Name`].
    pub fn principal(mut self, name: &str, hosts: &[&str], world: World) -> Builder {
        let principal = component(Source::Native, world, hosts);
        self.components.insert(self::name(name), (principal, None));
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

    /// Runs `program` for the program `name` on every host, given the host it runs on: a program
    /// whose state is each host's own, as a machine's `systemctl` is. It is found before a program
    /// [`Builder::program`] runs of the same name.
    pub fn host_program<F, R>(mut self, name: &str, program: F) -> Builder
    where
        F: Fn(&str, Command, Vec<u8>) -> R + Send + Sync + 'static,
        R: Future<Output = Output> + Send + 'static,
    {
        let program: HostProgram =
            Arc::new(move |host, command, stdin| Box::pin(program(host, command, stdin)));
        self.host_programs.push((name.to_owned(), program));
        self
    }

    /// Makes `paths`, each an absolute path of a host, under every host's root as it starts: the
    /// directories its image holds, which a component's `filesystem` grant may name.
    pub fn paths(mut self, paths: &[&str]) -> Builder {
        self.paths.extend(paths.iter().map(|&path| path.to_owned()));
        self
    }

    /// Writes `contents` as the file `path`, an absolute path of a host, under every host's root
    /// as it starts: a file its image holds, as `/proc/sys/kernel/random/boot_id`.
    pub fn file(mut self, path: &str, contents: &[u8]) -> Builder {
        self.files.push((path.to_owned(), contents.to_vec()));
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

    /// Makes `hosts`, in order, the builders; none where unset.
    ///
    /// # Panics
    ///
    /// Panics where a host is no [`Name`].
    pub fn builders(mut self, hosts: &[&str]) -> Builder {
        self.builders = hosts.iter().map(|&host| name(host)).collect();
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

    /// Returns the locket's hosts as machines, which act once [`Builder::build`] has built it: a
    /// vendor's stand-in that makes a machine holds them, and joins its host.
    pub fn hosts(&self) -> Hosts {
        self.machines.clone()
    }

    /// Sweeps each host's collector each `every`, in place of [`blob::COLLECT`].
    pub fn collect(mut self, every: Duration) -> Builder {
        self.collect = every;
        self
    }

    /// Starts the hosts, each with the components of the release as its release and the apps
    /// placed on it in its store, and hands each but the undeclared ones the declaration, signed.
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
            logs: self.stores.clone(),
            objects: self.stores.clone(),
            builders: self.builders.clone(),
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
            match wasm {
                Some(Wasm::Release(path)) => {
                    let app = App::read(name.as_str(), &path).await;
                    component.world = app.world.clone();
                    let file = release.join(name.as_str());
                    std::fs::create_dir_all(&file).expect("the release directory is created");
                    std::fs::write(file.join(WASM), &app.wasm).expect("the release is written");
                    compiled.push(app.compiled);
                }
                Some(Wasm::App(path)) => {
                    let app = App::read(name.as_str(), &path).await;
                    component.world = app.world.clone();
                    component.source = Source::Store(app.built());
                    for host in &component.hosts {
                        app.write(&directories(directory.path(), host).root);
                    }
                    compiled.push(app.compiled);
                }
                None => {}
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
        let mut boots = BTreeMap::new();
        for name in &self.hosts {
            let free = self.free.get(name).copied().unwrap_or(u64::MAX);
            boots.insert(name.clone(), Boot { free });
        }
        let machines = Arc::new(Machines {
            directory: directory.path().to_owned(),
            root,
            relay: self.relay,
            network,
            loopback: self.iroh.then_some(loopback),
            release,
            programs: self.programs,
            host_programs: self.host_programs,
            paths: self.paths,
            files: self.files,
            vendors: self.vendors,
            seed: self.seed,
            collect: self.collect,
            boots: Mutex::new(boots),
            running: Mutex::new(BTreeMap::new()),
            granted: Mutex::new(BTreeMap::new()),
        });
        for name in &self.hosts {
            let id = machines.credential(name).seed().id();
            let host = Host {
                id,
                platform: Platform::X86_64Linux,
                system: None,
                machine: None,
                network: self.networks.get(name).cloned().unwrap_or_default(),
            };
            declaration.hosts.insert(name.clone(), host);
        }
        for name in &self.hosts {
            machines.grant(&declaration, name);
            machines.start(name, &[]).await;
        }
        drop(self.machines.0.set(machines));
        let locket = Locket {
            hosts: self.machines,
            declaration,
            compiled,
            directory,
        };
        let signed = locket.sign(&locket.declaration);
        for name in &self.hosts {
            if self.undeclared.contains(name) {
                continue;
            }
            if let Err(error) = locket.host(name).declare(signed.clone()) {
                panic!("`{name}` refused the declaration: {error}");
            }
        }
        locket
    }
}

/// What starts a host's kernel again: its store's room.
struct Boot {
    /// The bytes free on its store; unbounded where `u64::MAX`.
    free: u64,
}

/// The hosts of a test locket as machines: what starts each, and the kernel of each that runs.
struct Machines {
    directory: PathBuf,
    root: Seed<Root>,
    relay: Option<RelayUrl>,
    network: Network,
    loopback: Option<Loopback>,
    release: PathBuf,
    programs: Programs,
    host_programs: Vec<(String, HostProgram)>,
    paths: Vec<String>,
    files: Vec<(String, Vec<u8>)>,
    vendors: BTreeMap<String, Vendor>,
    seed: u64,
    collect: Duration,
    boots: Mutex<BTreeMap<Name, Boot>>,
    running: Mutex<BTreeMap<Name, Kernel>>,
    /// The paths each host's components are granted, made again where the host is lost.
    granted: Mutex<BTreeMap<Name, Vec<String>>>,
}

impl Machines {
    /// Returns the credential of the host `name`, which the locket's key derives.
    fn credential(&self, name: &Name) -> Credential<identity::Host> {
        let names = Names {
            locket: NAME,
            host: name.clone(),
        };
        Credential::new(&self.root, names, self.relay.clone())
    }

    /// Makes each path a `filesystem` grant of a component `declaration` places on the host
    /// `name` names, under its root, and keeps them to make again.
    fn grant(&self, declaration: &Declaration, name: &Name) {
        let placed = declaration.components.values();
        let placed = placed.filter(|component| component.runs_on(name));
        let paths: Vec<String> = placed
            .flat_map(|component| component.grants.filesystem.keys().cloned())
            .collect();
        let root = directories(&self.directory, name).root;
        made(&root, &paths);
        lock(&self.granted).insert(name.clone(), paths);
    }

    /// Starts the kernel of the host `name` from its directories, as at boot: it runs the
    /// declaration it kept. `booted` are the files of this boot alone, each an absolute path of
    /// the host and its contents, written after the image's.
    ///
    /// # Panics
    ///
    /// Panics where the host has no boot, is running, or does not start.
    async fn start(&self, name: &Name, booted: &[(String, Vec<u8>)]) {
        assert!(
            !lock(&self.running).contains_key(name),
            "`{name}` is running"
        );
        let free = {
            let boots = lock(&self.boots);
            let boot = boots
                .get(name)
                .unwrap_or_else(|| panic!("no host `{name}`"));
            boot.free
        };
        let credential = self.credential(name);
        let endpoint = match &self.loopback {
            Some(loopback) => {
                let key = credential.seed().endpoint_key();
                let endpoint = net::Endpoint::builder(key).loopback(loopback);
                let endpoint = endpoint.alpns(crate::ALPNS).bind();
                endpoint.await.expect("the endpoint binds")
            }
            None => self
                .network
                .endpoint(EndpointId::from(credential.seed().id())),
        };
        let directories = directories(&self.directory, name);
        made(&directories.root, &self.paths);
        for (path, contents) in self.files.iter().chain(booted) {
            let file = directories.root.join(path.trim_start_matches('/'));
            if let Some(parent) = file.parent() {
                std::fs::create_dir_all(parent).expect("the file's directory is made");
            }
            std::fs::write(&file, contents).expect("the image's file is written");
        }
        let own = Programs::default();
        for (program, run) in &self.host_programs {
            let (run, host) = (run.clone(), name.to_string());
            own.insert(program, move |command, stdin| run(&host, command, stdin));
        }
        let programs = HostPrograms {
            own,
            shared: self.programs.clone(),
        };
        let kernel = Kernel::host(credential, endpoint, directories)
            .release(&self.release)
            .proc(programs)
            .clock(Paused::new(EPOCH))
            .room(Room::Memory(free))
            .vendors(self.vendors.clone())
            .collect(self.collect)
            .seed(self.seed)
            .stderr()
            .start()
            .await
            .unwrap_or_else(|error| panic!("`{name}` does not start: {error}"));
        lock(&self.running).insert(name.clone(), kernel);
    }

    /// Stops the kernel of the host `name`, as its machine powered off; returns whether it ran.
    async fn stop(&self, name: &Name) -> bool {
        let kernel = lock(&self.running).remove(name);
        match kernel {
            Some(kernel) => {
                kernel.stop().await;
                true
            }
            None => false,
        }
    }

    /// Returns the kernel of the host `name`, where it runs.
    fn kernel(&self, name: &str) -> Option<Kernel> {
        lock(&self.running).get(name).cloned()
    }
}

/// A host's programs: those whose state is its own, then the locket's.
struct HostPrograms {
    own: Programs,
    shared: Programs,
}

impl Proc for HostPrograms {
    fn spawn(&self, command: Command) -> io::Result<Process> {
        match self.own.spawn(command.clone()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => self.shared.spawn(command),
            spawned => spawned,
        }
    }
}

/// Makes each of `paths`, an absolute path of a host, under its `root`.
///
/// # Panics
///
/// Panics where a directory is not made.
fn made(root: &Path, paths: &[String]) {
    for path in paths {
        let path = root.join(path.trim_start_matches('/'));
        std::fs::create_dir_all(&path)
            .unwrap_or_else(|error| panic!("`{}` is not made: {error}", path.display()));
    }
}

/// Returns the guard of `mutex`, whose state every holder leaves whole.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The hosts of a test locket, as machines that stop, start, are lost and join. A handle taken
/// from the [`Builder`] acts once the locket is built; clones share the hosts.
#[derive(Clone, Default)]
pub struct Hosts(Arc<OnceLock<Arc<Machines>>>);

impl fmt::Debug for Hosts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let running = self
            .0
            .get()
            .map(|machines| lock(&machines.running).keys().cloned().collect::<Vec<_>>());
        f.debug_struct("Hosts")
            .field("running", &running)
            .finish_non_exhaustive()
    }
}

impl Hosts {
    /// Returns the machines.
    ///
    /// # Panics
    ///
    /// Panics before the locket is built.
    fn machines(&self) -> &Arc<Machines> {
        self.0.get().expect("the locket is built")
    }

    /// Stops the host `name`'s kernel, as its machine powered off: its endpoint leaves the
    /// network, what is in flight to or from it ends with an error, and its log's store closes.
    /// Its directories stay. Returns whether it ran.
    pub async fn stop(&self, name: &str) -> bool {
        self.machines().stop(&self::name(name)).await
    }

    /// Starts the host `name`'s kernel from its directories, as at boot: it runs the
    /// declaration it kept, and reaches the log once the store hosts answer.
    ///
    /// # Panics
    ///
    /// Panics where the locket has no such host, or it runs.
    pub async fn start(&self, name: &str) {
        self.machines().start(&self::name(name), &[]).await;
    }

    /// Reboots the host `name`: stops its kernel and starts it again from its directories, with
    /// `booted`, each an absolute path of the host and its contents, written as this boot's own
    /// files after the image's, as a boot's `/proc/sys/kernel/random/boot_id`.
    ///
    /// # Panics
    ///
    /// Panics as [`Hosts::start`] does.
    pub async fn reboot(&self, name: &str, booted: &[(&str, &[u8])]) {
        let machines = self.machines();
        let name = self::name(name);
        machines.stop(&name).await;
        let booted: Vec<(String, Vec<u8>)> = booted
            .iter()
            .map(|&(path, contents)| (path.to_owned(), contents.to_vec()))
            .collect();
        machines.start(&name, &booted).await;
    }

    /// Stops the host `name`, empties its directories, and starts it again: a machine made
    /// again, which waits for a declaration.
    ///
    /// # Panics
    ///
    /// Panics as [`Hosts::start`] does, or where a directory is not removed.
    pub async fn lose(&self, name: &str) {
        let machines = self.machines();
        let name = self::name(name);
        machines.stop(&name).await;
        let directories = directories(&machines.directory, &name);
        for path in [&directories.root, &directories.state] {
            std::fs::remove_dir_all(path).expect("the host's directory is removed");
        }
        let directories = self::directories(&machines.directory, &name);
        let granted = lock(&machines.granted)
            .get(&name)
            .cloned()
            .unwrap_or_default();
        made(&directories.root, &granted);
        machines.start(&name, &[]).await;
    }

    /// Starts the host `name`, which no declaration names yet, with its credential, as a machine
    /// a provider makes: it waits for a declaration. A host that runs already is left as it is.
    pub async fn join(&self, name: &str) {
        let machines = self.machines();
        let name = self::name(name);
        if lock(&machines.running).contains_key(&name) {
            return;
        }
        lock(&machines.boots)
            .entry(name.clone())
            .or_insert(Boot { free: u64::MAX });
        machines.start(&name, &[]).await;
    }

    /// Returns the kernel of the host `name`, where it runs.
    pub fn kernel(&self, name: &str) -> Option<Kernel> {
        self.machines().kernel(name)
    }

    /// Returns the endpoint id of the host `name`, which its credential derives.
    pub fn id(&self, name: &str) -> EndpointId {
        let credential = self.machines().credential(&self::name(name));
        EndpointId::from(credential.seed().id())
    }

    /// Returns the directories of the host `name`, as [`Locket::directories`] does.
    pub fn directories(&self, name: &str) -> Directories {
        directories(&self.machines().directory, name)
    }

    /// Returns the hosts whose kernels run, by name.
    pub fn running(&self) -> BTreeSet<Name> {
        lock(&self.machines().running).keys().cloned().collect()
    }
}

/// What a schedule of faults did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// Two hosts partitioned from each other.
    Partition(Name, Name),
    /// Two hosts' partition healed.
    Heal(Name, Name),
    /// A host stopped.
    Stop(Name),
    /// A host started again.
    Start(Name),
}

/// A schedule of faults over some of a locket's hosts, drawn from its seed, running until
/// [`Faults::end`]: every 200 ms to 2 s of tokio's time, one of a partition of two hosts, the
/// heal of one, the stop of a host while none is stopped, or its start.
pub struct Faults {
    hosts: Hosts,
    names: Vec<Name>,
    applied: Arc<Mutex<Vec<Fault>>>,
    _schedule: AbortOnDropHandle<()>,
}

impl fmt::Debug for Faults {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Faults")
            .field("applied", &*lock(&self.applied))
            .finish_non_exhaustive()
    }
}

impl Faults {
    /// Ends the schedule: heals every partition between its hosts and starts each it stopped.
    /// Returns what it did, in order.
    pub async fn end(self) -> Vec<Fault> {
        let Faults {
            hosts,
            names,
            applied,
            _schedule,
        } = self;
        drop(_schedule);
        let network = &hosts.machines().network;
        for a in &names {
            for b in &names {
                network.heal(hosts.id(a), hosts.id(b));
            }
        }
        let running = hosts.running();
        for name in names.iter().filter(|name| !running.contains(*name)) {
            hosts.start(name).await;
        }

        lock(&applied).clone()
    }
}

/// Runs the schedule of faults over `names` of `hosts`, drawn from `seed`, recording each in
/// `applied`.
async fn schedule(hosts: Hosts, names: Vec<Name>, seed: u64, applied: Arc<Mutex<Vec<Fault>>>) {
    let mut random = StdRng::seed_from_u64(seed ^ 0x6661_756c_7473);
    let mut partitioned: Vec<(Name, Name)> = Vec::new();
    let mut stopped: Option<Name> = None;
    loop {
        let wait = random.random_range(200..2_000);
        tokio::time::sleep(Duration::from_millis(wait)).await;
        let fault = match random.random_range(0..4) {
            0 if names.len() > 1 => {
                let a = random.random_range(0..names.len());
                let b = (a + random.random_range(1..names.len())) % names.len();
                let (a, b) = (names[a].clone(), names[b].clone());
                hosts
                    .machines()
                    .network
                    .partition(hosts.id(&a), hosts.id(&b));
                partitioned.push((a.clone(), b.clone()));
                Fault::Partition(a, b)
            }
            1 if !partitioned.is_empty() => {
                let (a, b) = partitioned.remove(random.random_range(0..partitioned.len()));
                hosts.machines().network.heal(hosts.id(&a), hosts.id(&b));
                Fault::Heal(a, b)
            }
            2 if stopped.is_none() => {
                let host = names[random.random_range(0..names.len())].clone();
                hosts.stop(&host).await;
                stopped = Some(host.clone());
                Fault::Stop(host)
            }
            3 if stopped.is_some() => {
                let host = stopped.take().expect("a host is stopped");
                hosts.start(&host).await;
                Fault::Start(host)
            }
            _ => continue,
        };
        lock(&applied).push(fault);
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

/// An app's WebAssembly as the test locket states it: the store path it is in, and its world.
#[derive(Clone)]
pub struct App {
    /// The store path: `/nix/store/<digest>-<name>`, its digest 32 characters of nix's base-32
    /// alphabet that the WebAssembly's hash derives.
    pub path: StorePath,
    /// The interfaces it imports and exports.
    pub world: World,
    wasm: Vec<u8>,
    /// The WebAssembly compiled, held while the app is, so each kernel shares the compilation.
    compiled: Compiled,
}

impl fmt::Debug for App {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("App")
            .field("path", &self.path)
            .field("world", &self.world)
            .finish_non_exhaustive()
    }
}

impl App {
    /// Reads the file `wasm`, the WebAssembly of the app `name`, and compiles it.
    ///
    /// # Panics
    ///
    /// Panics where the file does not read or compile.
    pub async fn read(name: &str, wasm: impl AsRef<Path>) -> App {
        const ALPHABET: &[u8; 32] = b"0123456789abcdfghijklmnpqrsvwxyz";
        let file = wasm.as_ref();
        let wasm = std::fs::read(file)
            .unwrap_or_else(|error| panic!("`{}` does not read: {error}", file.display()));
        let compiled = Compiled::new(Bytes::from(wasm.clone())).await;
        let compiled = compiled
            .unwrap_or_else(|error| panic!("`{}` does not compile: {error:#}", file.display()));
        let digest: String = blake3::hash(&wasm).as_bytes()[..32]
            .iter()
            .map(|byte| char::from(ALPHABET[usize::from(byte % 32)]))
            .collect();
        App {
            path: StorePath(format!("/nix/store/{digest}-{name}")),
            world: compiled.world(),
            wasm,
            compiled,
        }
    }

    /// Returns its store path, made by a derivation of its name on `aarch64-linux`.
    pub fn built(&self) -> Built {
        Built {
            path: self.path.clone(),
            derivation: Derivation {
                path: StorePath(format!("{}.drv", self.path)),
                platform: Platform::Aarch64Linux,
            },
        }
    }

    /// Writes its `component.wasm` in its store path under `root`.
    ///
    /// # Panics
    ///
    /// Panics where the file is not written.
    fn write(&self, root: &Path) {
        let directory = root.join(self.path.0.trim_start_matches('/'));
        std::fs::create_dir_all(&directory).expect("the store path's directory is made");
        std::fs::write(directory.join(WASM), &self.wasm).expect("the app is written");
    }
}

/// Hosts, in one process.
pub struct Locket {
    hosts: Hosts,
    declaration: Declaration,
    /// The components compiled, held while the locket runs them.
    compiled: Vec<Compiled>,
    directory: tempfile::TempDir,
}

impl fmt::Debug for Locket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Locket")
            .field("hosts", &self.hosts)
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
            edits: Vec::new(),
            programs: Programs::default(),
            iroh: false,
            stores: Vec::new(),
            builders: Vec::new(),
            edges: Vec::new(),
            networks: BTreeMap::new(),
            relay: None,
            topics: BTreeMap::new(),
            vendors: BTreeMap::new(),
            free: BTreeMap::new(),
            collect: blob::COLLECT,
            machines: Hosts::default(),
            host_programs: Vec::new(),
            paths: Vec::new(),
            files: Vec::new(),
        }
    }

    /// Returns the kernel of the host `name`.
    ///
    /// # Panics
    ///
    /// Panics where the host's kernel does not run.
    pub fn host(&self, name: &str) -> Kernel {
        self.hosts
            .kernel(name)
            .unwrap_or_else(|| panic!("no host `{name}` runs"))
    }

    /// Returns `blob` of the host `name`.
    ///
    /// # Panics
    ///
    /// Panics where the host's kernel does not run.
    pub fn blob(&self, name: &str) -> blob::Component {
        self.host(name).natives().1.clone()
    }

    /// Returns `log` of the host `name`, as the kernel holds it.
    ///
    /// # Panics
    ///
    /// Panics where the host's kernel does not run.
    pub fn log(&self, name: &str) -> log::Component {
        self.host(name).natives().0.clone()
    }

    /// Returns the hosts, as machines that stop, start, are lost and join.
    pub fn hosts(&self) -> &Hosts {
        &self.hosts
    }

    /// Stops the host `name`, as [`Hosts::stop`] does.
    pub async fn stop(&self, name: &str) -> bool {
        self.hosts.stop(name).await
    }

    /// Starts the host `name` from its directories, as [`Hosts::start`] does.
    pub async fn start(&self, name: &str) {
        self.hosts.start(name).await;
    }

    /// Makes the host `name` again, empty, as [`Hosts::lose`] does.
    pub async fn lose(&self, name: &str) {
        self.hosts.lose(name).await;
    }

    /// Starts the new host `name`, waiting for a declaration, as [`Hosts::join`] does.
    pub async fn join(&self, name: &str) {
        self.hosts.join(name).await;
    }

    /// Runs a schedule of faults over the hosts `names`, drawn from the locket's seed, until
    /// [`Faults::end`].
    ///
    /// # Panics
    ///
    /// Panics where a host is no [`Name`].
    pub fn faults(&self, names: &[&str]) -> Faults {
        let names: Vec<Name> = names.iter().map(|&host| name(host)).collect();
        let applied = Arc::default();
        let seed = self.hosts.machines().seed;
        let schedule = schedule(
            self.hosts.clone(),
            names.clone(),
            seed,
            Arc::clone(&applied),
        );
        Faults {
            hosts: self.hosts.clone(),
            names,
            applied,
            _schedule: AbortOnDropHandle::new(tokio::spawn(schedule)),
        }
    }

    /// Returns the seed every key and all randomness of the locket derive from.
    pub fn seed(&self) -> u64 {
        self.hosts.machines().seed
    }

    /// Returns the builder of an operator's kernel of the locket, running `components`, its
    /// files in `directories`: on the locket's network, under the locket's key, with the
    /// locket's programs, clock, vendors, seed and release, its `blob` store in memory, its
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
        let machines = self.hosts.machines();
        let key: Seed<Level> = machines.root.child(&NAME);
        let endpoint = match &machines.loopback {
            Some(loopback) => {
                let endpoint = net::Endpoint::builder(key.endpoint_key()).loopback(loopback);
                let endpoint = endpoint.alpns(crate::ALPNS).bind();
                endpoint.await.expect("the endpoint binds")
            }
            None => machines.network.endpoint(EndpointId::from(key.id())),
        };
        for path in [&directories.root, &directories.state] {
            std::fs::create_dir_all(path).expect("the operator's directories are created");
        }
        Kernel::operator(NAME, key, components, endpoint, directories)
            .release(&machines.release)
            .proc(machines.programs.clone())
            .clock(Paused::new(EPOCH))
            .room(Room::Memory(u64::MAX))
            .vendors(machines.vendors.clone())
            .seed(machines.seed)
            .stderr()
    }

    /// Returns the root seed every key of the locket derives from.
    pub fn root(&self) -> &Seed<Root> {
        &self.hosts.machines().root
    }

    /// Returns the network in memory between the kernels.
    pub fn network(&self) -> &Network {
        &self.hosts.machines().network
    }

    /// Returns the declaration the locket was built with.
    pub fn declaration(&self) -> &Declaration {
        &self.declaration
    }

    /// Writes `app` in its store path under the root of the host `host`, as the host's nix
    /// fetches it.
    ///
    /// # Panics
    ///
    /// Panics where the file is not written.
    pub fn place(&self, host: &str, app: &App) {
        app.write(&self.directories(host).root);
    }

    /// Removes the store path of `app` from under the root of the host `host`.
    ///
    /// # Panics
    ///
    /// Panics where the host holds the store path and it is not removed.
    pub fn remove(&self, host: &str, app: &App) {
        let root = self.directories(host).root;
        let directory = root.join(app.path.0.trim_start_matches('/'));
        if let Err(error) = std::fs::remove_dir_all(&directory)
            && error.kind() != io::ErrorKind::NotFound
        {
            panic!("`{}` is not removed: {error}", directory.display());
        }
    }

    /// Returns the directories of the host `name`. A path a component's `filesystem` grant names
    /// is under `root`, made before the host's components start: `/data` is `root.join("data")`.
    pub fn directories(&self, name: &str) -> Directories {
        directories(self.directory.path(), name)
    }

    /// Returns `declaration` signed by the locket's key.
    pub fn sign(&self, declaration: &Declaration) -> Signed {
        let key: Seed<Level> = self.root().child(&NAME);
        Signed::sign(declaration, &key)
    }

    /// Hands each host that runs `declaration`, signed.
    ///
    /// # Panics
    ///
    /// Panics where a host refuses it.
    pub fn declare(&self, declaration: &Declaration) {
        let signed = self.sign(declaration);
        let running = lock(&self.hosts.machines().running).clone();
        for (name, kernel) in &running {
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
        let response = self.host(host).http(sender, request).await;
        response.expect("a request through `wasi:http/handler` is answered its status")
    }

    /// Waits until every component of every host that runs runs.
    ///
    /// # Panics
    ///
    /// Panics where one has not run after a minute of tokio's time.
    pub async fn running(&self) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let running = lock(&self.hosts.machines().running).clone();
            let statuses: Vec<_> = running.values().map(Kernel::status).collect();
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

impl HostWallClock for Paused {
    fn resolution(&self) -> Duration {
        Duration::from_nanos(1)
    }

    fn now(&self) -> Duration {
        self.epoch + self.start.elapsed()
    }
}

impl HostMonotonicClock for Paused {
    fn resolution(&self) -> u64 {
        1
    }

    fn now(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_nanos()).unwrap_or(u64::MAX)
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

/// A table of fake programs by name, in place of the host's. Clones share the table.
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

/// A component compiled, held while a test runs it: each kernel of the process that loads it
/// while this is held shares the compilation.
#[derive(Clone)]
struct Compiled(Arc<wasmtime::component::Component>);

impl fmt::Debug for Compiled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Compiled").finish_non_exhaustive()
    }
}

impl Compiled {
    /// Compiles `wasm`, a component, as a kernel compiles it.
    ///
    /// # Errors
    ///
    /// Returns wasmtime's error where `wasm` is no component.
    async fn new(wasm: Bytes) -> wasmtime::Result<Compiled> {
        let hash = Hash::of(&wasm);
        engine::compile(hash, wasm).await.map(Compiled)
    }

    /// Returns the component's world: the interfaces it imports and exports, but those of types
    /// alone.
    fn world(&self) -> World {
        let (ty, engine) = (self.0.component_type(), engine::engine());
        let named = |(name, item): (&str, ComponentExtern<'_>)| {
            (!link::types_only(&item.ty, engine)).then(|| name.to_owned())
        };
        World {
            imports: ty.imports(engine).filter_map(named).collect(),
            exports: ty.exports(engine).filter_map(named).collect(),
        }
    }
}
