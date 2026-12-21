//! [`Hosts`]: the hosts of a simulation, each a machine running a kernel that can be stopped,
//! started, lost and recreated; and [`Host`], the handle a test uses to act on one host.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use database::Database;
use identity::{Credential, EndpointId, Root, SecretKey, Seed};
use kernel::{Directories, Kernel};
use net::{Loopback, Network};
use object_store::memory::InMemory;
use parking_lot::Mutex;
use rand::rngs::StdRng;
use rand::{RngExt as _, SeedableRng as _};
use schema::database::Hash;
use schema::declaration::{Declaration, Platform};
use schema::nix::StorePath;
use schema::{Name, native};

use crate::bodies::Bodies;
use crate::clock::Paused;
use crate::internet::{Internet, Net, Reach};
use crate::invariants::Serials;
use crate::machine::Machine;
use crate::nix::Nix;
use crate::programs::Programs;
use crate::tasks::Tasks;

/// The directories every host's image contains, which the release's components read and write.
const IMAGE: [&str; 7] = [
    "nix/store",
    "nix/var/nix/gcroots",
    "proc/sys/kernel/random",
    "run/locket",
    "run/secrets",
    "var/cache/locket/nix",
    "var/log/locket",
];

/// The file on a host that contains the id of the current boot.
const BOOT_ID: &str = "proc/sys/kernel/random/boot_id";

/// The network that addresses machines installed by a person: 198.18.0.0/15, reserved by
/// RFC 2544.
const INSTALLED: Ipv4Addr = Ipv4Addr::new(198, 18, 0, 0);

/// The hosts of a simulation, and the services each one connects to.
pub(crate) struct Hosts {
    /// The simulation's directory. Each host's directory is `hosts/<host>` under it.
    pub(crate) directory: PathBuf,
    pub(crate) root: Seed<Root>,
    pub(crate) locket: Name,
    pub(crate) network: Network,
    /// The loopback that the kernels' iroh endpoints bind to instead of the in-memory network.
    pub(crate) loopback: Option<Loopback>,
    /// The release that every kernel loads its components from.
    pub(crate) release: PathBuf,
    pub(crate) seed: u64,
    /// The simulation's clock, which the operator and the internet read.
    pub(crate) clock: Paused,
    /// Whether each host's wall clock is skewed from [`Hosts::clock`] ([`Hosts::skew`]).
    pub(crate) skewed: bool,
    pub(crate) nix: Nix,
    pub(crate) internet: Internet,
    machines: Mutex<BTreeMap<Name, Machine>>,
    /// The store in which each host's `database` keeps bodies, in place of its disk.
    stores: Mutex<BTreeMap<Name, Bodies>>,
    /// Each running host's kernel, and the database it runs.
    running: Mutex<BTreeMap<Name, (Kernel, Database)>>,
    /// The serials each host's kernel has been seen to apply.
    pub(crate) serials: Serials,
    /// The tasks the simulation starts beside its kernels.
    pub(crate) tasks: Tasks,
    me: Weak<Hosts>,
}

impl std::fmt::Debug for Hosts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hosts")
            .field("running", &self.running.lock().keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// The parts that a simulation's hosts are created from.
pub(crate) struct Parts {
    pub(crate) directory: PathBuf,
    pub(crate) root: Seed<Root>,
    pub(crate) locket: Name,
    pub(crate) network: Network,
    pub(crate) loopback: Option<Loopback>,
    pub(crate) release: PathBuf,
    pub(crate) seed: u64,
    pub(crate) clock: Paused,
    pub(crate) skewed: bool,
    pub(crate) nix: Nix,
    pub(crate) vendors: Arc<crate::internet::Vendors>,
    pub(crate) net: Arc<Net>,
}

impl Hosts {
    /// Returns how far the wall clock of `host` is ahead of the simulation's, in milliseconds,
    /// or behind it where negative: zero unless clocks are skewed, and otherwise drawn from the
    /// seed and the host's name, within [`SKEW`](crate::SKEW).
    pub(crate) fn skew(&self, host: &Name) -> i64 {
        if !self.skewed {
            return 0;
        }
        let named = (host.as_str().bytes()).fold(self.seed, |seed, byte| {
            seed.rotate_left(8) ^ u64::from(byte)
        });
        let most = i64::try_from(crate::SKEW.as_millis()).expect("minutes of milliseconds");
        StdRng::seed_from_u64(named ^ 0x0073_6b65_7765_6400).random_range(-most..=most)
    }

    /// Creates the hosts described by `parts`, none of them running.
    pub(crate) fn new(parts: Parts) -> Arc<Hosts> {
        Arc::new_cyclic(|me: &Weak<Hosts>| Hosts {
            directory: parts.directory,
            root: parts.root,
            locket: parts.locket,
            network: parts.network,
            loopback: parts.loopback,
            release: parts.release,
            seed: parts.seed,
            clock: parts.clock,
            skewed: parts.skewed,
            nix: parts.nix,
            internet: Internet {
                vendors: parts.vendors,
                hosts: me.clone(),
                net: parts.net,
            },
            machines: Mutex::default(),
            stores: Mutex::default(),
            running: Mutex::default(),
            serials: Serials::default(),
            tasks: Tasks::default(),
            me: me.clone(),
        })
    }

    /// Returns the directories of `host`, creating them if needed.
    pub(crate) fn directories(&self, host: &Name) -> Directories {
        let directory = self.directory.join("hosts").join(host.as_str());
        let directories = Directories {
            root: directory.join("root"),
            state: directory.join("state"),
        };
        for path in [&directories.root, &directories.state] {
            std::fs::create_dir_all(path).expect("the host's directories are created");
        }
        directories
    }

    /// Returns the machine of `host`. The machine is created on first use, running the system of
    /// its image.
    pub(crate) fn machine(&self, host: &Name) -> Machine {
        let mut machines = self.machines.lock();
        let machine = machines.entry(host.clone()).or_insert_with(|| {
            let (system, root) = (self.nix.image(host), self.directories(host).root);
            let platform = self.nix.locket().hosts.get(host).map(|host| host.platform);
            let nixos = platform != Some(Platform::Aarch64Darwin);
            Machine::new(
                host.clone(),
                (system, nixos),
                root,
                self.clock,
                self.me.clone(),
            )
        });
        machine.clone()
    }

    /// Returns the store of the bodies of `host`, creating it on first use.
    pub(crate) fn store(&self, host: &Name) -> Bodies {
        self.stores.lock().entry(host.clone()).or_default().clone()
    }

    /// Returns the kernel of `host`, or `None` if it is not running.
    pub(crate) fn kernel(&self, host: &Name) -> Option<Kernel> {
        let running = self.running.lock();
        running.get(host).map(|(kernel, _)| kernel.clone())
    }

    /// Returns the log of each running host of `hosts` whose database is a member, read in
    /// their order.
    ///
    /// # Panics
    ///
    /// Panics if a member's store fails to read.
    pub(crate) fn logs<'h>(
        &self,
        hosts: impl IntoIterator<Item = &'h Name>,
    ) -> BTreeMap<Name, database::Log> {
        let mut logs = BTreeMap::new();
        for host in hosts {
            let Some(database) = self.database(host) else {
                continue;
            };
            let log = database.log();
            let log = log.unwrap_or_else(|error| panic!("the store of `{host}` fails: {error}"));
            logs.extend(log.map(|log| (host.clone(), log)));
        }
        logs
    }

    /// Returns the database that the kernel of `host` runs, or `None` if it is not running.
    pub(crate) fn database(&self, host: &Name) -> Option<Database> {
        let running = self.running.lock();
        running.get(host).map(|(_, database)| database.clone())
    }

    /// Records the serial that each running kernel applies.
    pub(crate) fn observe(&self) {
        for (host, kernel) in self.running() {
            self.serials.seen(&host, kernel.declaration().as_deref());
        }
    }

    /// Returns each system activated on each host's machine, with the wall clock's time of each
    /// activation.
    pub(crate) fn activations(&self) -> BTreeMap<Name, Vec<(Duration, StorePath)>> {
        let machines = self.machines.lock();
        let activations = machines
            .iter()
            .map(|(host, machine)| (host.clone(), machine.activations()));
        activations.collect()
    }

    /// Returns the running kernels, by host.
    pub(crate) fn running(&self) -> BTreeMap<Name, Kernel> {
        let running = self.running.lock();
        let kernels = running
            .iter()
            .map(|(host, (kernel, _))| (host.clone(), kernel.clone()));
        kernels.collect()
    }

    /// Returns the endpoint of a kernel with the key `key` and the id `id`. With a loopback, the
    /// endpoint is bound on it by iroh and has the loopback interface's addresses; otherwise it
    /// is on the in-memory network with `addresses`.
    pub(crate) async fn endpoint(
        &self,
        key: SecretKey,
        id: EndpointId,
        addresses: BTreeSet<IpAddr>,
    ) -> net::Endpoint {
        match &self.loopback {
            Some(loopback) => {
                let endpoint = net::Endpoint::builder(key).loopback(loopback);
                let endpoint = endpoint.bind();
                endpoint.await.expect("the endpoint binds on loopback")
            }
            None => self.network.endpoint(id, addresses),
        }
    }

    /// Returns the IP addresses of the machine of `host`. For a machine created by a vendor's
    /// stand-in, this is the address the stand-in lists for it. For a machine installed by a
    /// person, it is the address in [`INSTALLED`] whose low 17 bits are taken from the first bytes
    /// of the endpoint id derived from the host's credential.
    pub(crate) fn addresses(&self, host: &Name) -> BTreeSet<IpAddr> {
        let instance = format!("{}-{host}", self.locket);
        let listed = self.internet.vendors.google.lock().address(&instance);
        let address = listed.unwrap_or_else(|| {
            let id = EndpointId::from(self.credential(host).seed().id());
            let [a, b, c, ..] = *id.as_bytes();
            let low = u32::from_be_bytes([0, a, b, c]) & 0x1_ffff;
            IpAddr::V4(Ipv4Addr::from(u32::from(INSTALLED) | low))
        });
        BTreeSet::from([address])
    }

    /// Returns the network as the place `place` reaches it.
    pub(crate) fn reach(&self, place: &str) -> Reach {
        Reach {
            net: Arc::clone(&self.internet.net),
            place: place.to_owned(),
            vendors: Arc::clone(&self.internet.vendors),
        }
    }

    /// Returns the credential of `host`, derived from the root key, with the locket's relay, as
    /// a person writes it when installing the machine.
    fn credential(&self, host: &Name) -> Credential<identity::Host> {
        self.nix.locket().credential(&self.root, host)
    }

    /// Returns the path below a host's root of its credential, on its ESP.
    fn on_disk() -> &'static Path {
        let path = Path::new(Credential::<identity::Host>::PATH);
        path.strip_prefix("/")
            .expect("the credential's path is absolute")
    }

    /// Starts the kernel of `host` from its directories, as at boot. The kernel runs the
    /// declaration it has stored, with the credential on the host's disk, or for a machine a
    /// person installs, the credential they write.
    ///
    /// # Panics
    ///
    /// Panics if the host is already running, if the credential on its disk is not a host's, or
    /// if its kernel fails to start.
    pub(crate) async fn start(&self, host: &Name) {
        assert!(self.kernel(host).is_none(), "`{host}` runs");
        let directories = self.directories(host);
        let path = directories.root.join(Hosts::on_disk());
        let credential = match path.exists() {
            true => Credential::read(&path)
                .unwrap_or_else(|error| panic!("`{host}` has no credential on its disk: {error}")),
            false => self.credential(host),
        };
        let seed = credential.seed();
        let addresses = self.addresses(host);
        self.internet.net.place(host.as_str(), addresses.clone());
        let endpoint = self
            .endpoint(seed.endpoint_key(), EndpointId::from(seed.id()), addresses)
            .await;
        for path in IMAGE {
            std::fs::create_dir_all(directories.root.join(path)).expect("the image's directory");
        }
        let machine = self.machine(host);
        let boot_id = format!("{}\n", machine.state().boot_id);
        std::fs::write(directories.root.join(BOOT_ID), boot_id).expect("the boot's id");
        self.nix.root(host, directories.root.clone());
        let programs = Programs {
            machine: host.clone(),
            root: directories.root.clone(),
            hosts: self.me.clone(),
        };
        let disk = Arc::new(self.store(host));
        let kernel = Kernel::host(credential, endpoint, directories)
            .native(native::DATABASE, |kernel| Database::with_disk(kernel, disk))
            .release(&self.release)
            .proc(programs)
            .clock(self.clock.skewed(self.skew(host)))
            .seed(self.seed)
            .network(self.reach(host.as_str()))
            .ordered()
            .start()
            .await
            .unwrap_or_else(|error| panic!("`{host}` does not start: {error}"));
        let database = kernel.native::<Database>(&native::DATABASE);
        let database = database.expect("the kernel runs the database").clone();
        self.serials.seen(host, kernel.declaration().as_deref());
        self.running.lock().insert(host.clone(), (kernel, database));
    }

    /// Stops the kernel of `host`, as if its machine were powered off. Returns whether it was
    /// running.
    pub(crate) async fn stop(&self, host: &Name) -> bool {
        let kernel = self.running.lock().remove(host);
        match kernel {
            Some((kernel, _)) => {
                self.serials.seen(host, kernel.declaration().as_deref());
                kernel.stop().await;
                true
            }
            None => false,
        }
    }

    /// Stops and starts the kernel of `host`.
    pub(crate) async fn reboot(&self, host: &Name) {
        self.stop(host).await;
        self.start(host).await;
    }

    /// Reboots `host` in a task of the simulation, as a machine reboots after it has responded:
    /// stops its kernel, empties what the boot does not keep ([`Machine::empty`]), and starts the
    /// kernel.
    pub(crate) fn rebooted(&self, host: &Name) {
        if let Some(hosts) = self.me.upgrade() {
            let host = host.clone();
            self.tasks.spawn(async move {
                hosts.stop(&host).await;
                hosts.machine(&host).empty();
                hosts.start(&host).await;
            });
        }
    }

    /// Stops `host`, empties its directories and its bodies, recreates its machine, and
    /// starts it. The host then behaves as a new machine waiting for a declaration.
    pub(crate) async fn lose(&self, host: &Name) {
        self.stop(host).await;
        self.serials.forget(host);
        let directory = self.directory.join("hosts").join(host.as_str());
        std::fs::remove_dir_all(&directory).expect("the host's directory is removed");
        self.machines.lock().remove(host);
        self.stores.lock().remove(host);
        self.nix.forget(host);
        self.start(host).await;
    }

    /// Creates each guest of the Mac `mac`, whose root is `root`, as its hypervisor's module does at
    /// an activation: a guest that does not run and whose credential the Mac's `nix-darwin` placed
    /// as `/run/secrets/<guest>.cred` starts with that credential on its ESP. A guest whose
    /// credential is not placed is not created.
    pub(crate) fn create_guests(&self, mac: &Name, root: &Path) {
        let locket = self.nix.locket();
        for guest in locket.guests(mac) {
            let placed = root.join("run/secrets").join(format!("{guest}.cred"));
            if let Ok(credential) = std::fs::read(placed) {
                self.joined(guest, credential);
            }
        }
    }

    /// Starts `host` in a task of the simulation, as a machine starts once it is created with
    /// `credential` on its ESP: by its vendor, or by its Mac's hypervisor.
    pub(crate) fn joined(&self, host: &Name, credential: Vec<u8>) {
        if let Some(hosts) = self.me.upgrade() {
            let host = host.clone();
            self.tasks
                .spawn(async move { hosts.join(&host, credential).await });
        }
    }

    /// Starts `host`, a machine created with `credential` on its ESP, if the files declare it and it
    /// is not running. It boots with that credential.
    async fn join(&self, host: &Name, credential: Vec<u8>) {
        if self.nix.configured(host).is_none() || self.kernel(host).is_some() {
            return;
        }
        let path = self.directories(host).root.join(Hosts::on_disk());
        let directory = path.parent().expect("the credential is in a directory");
        std::fs::create_dir_all(directory).expect("the ESP's directories are created");
        std::fs::write(&path, credential).expect("the credential is written");
        self.start(host).await;
    }
}

/// A host of a simulation. A test can stop, start, reboot and lose its kernel, read and write its
/// disk and bodies, and read the kernel's status.
#[derive(Debug, Clone)]
pub struct Host {
    hosts: Arc<Hosts>,
    name: Name,
}

impl Host {
    /// Returns the host `name` of `hosts`.
    pub(crate) fn new(hosts: Arc<Hosts>, name: Name) -> Host {
        Host { hosts, name }
    }

    /// Stops the host's kernel, as if its machine were powered off. Its directories are kept.
    pub async fn stop(&self) {
        self.hosts.stop(&self.name).await;
    }

    /// Starts the host's kernel from its directories, as at boot.
    ///
    /// # Panics
    ///
    /// Panics if the host is already running, or if its kernel fails to start.
    pub async fn start(&self) {
        self.hosts.start(&self.name).await;
    }

    /// Stops and starts the host's kernel.
    ///
    /// # Panics
    ///
    /// Panics in the same cases as [`Host::start`].
    pub async fn reboot(&self) {
        self.hosts.reboot(&self.name).await;
    }

    /// Stops the host, empties its directories and its stores, and starts it again as a new
    /// machine waiting for a declaration.
    ///
    /// # Panics
    ///
    /// Panics if a directory cannot be removed, or if the kernel fails to start.
    pub async fn lose(&self) {
        self.hosts.lose(&self.name).await;
    }

    /// Returns the host's machine.
    #[must_use]
    pub fn machine(&self) -> Machine {
        self.hosts.machine(&self.name)
    }

    /// Returns the directories in which the host's kernel keeps its files, creating them if
    /// needed: the root, under which each path on the host lives (`/run/secrets` is
    /// `root.join("run/secrets")`), and the state directory.
    #[must_use]
    pub fn directories(&self) -> Directories {
        self.hosts.directories(&self.name)
    }

    /// Returns the contents of each file under `path` in the host's root, keyed by its path
    /// relative to `path`.
    #[must_use]
    pub fn files(&self, path: &str) -> BTreeMap<PathBuf, Vec<u8>> {
        self.read(&self.directories().root, path)
    }

    /// Returns the contents of each file under `path` in the kernel's state directory, keyed by
    /// its path relative to `path`: a component's state is under its name, as `edge/certificates`.
    #[must_use]
    pub fn state(&self, path: &str) -> BTreeMap<PathBuf, Vec<u8>> {
        self.read(&self.directories().state, path)
    }

    /// Returns the contents of each file under `path` in `base`, keyed by its path relative to
    /// `path`.
    fn read(&self, base: &Path, path: &str) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        Host::walk(&base.join(path.trim_start_matches('/')), |below, path| {
            if path.is_dir() {
                return true;
            }
            if let Ok(bytes) = std::fs::read(path) {
                files.insert(below, bytes);
            }
            false
        });
        files
    }

    /// Returns the target of each symbolic link under `path` in the host's root, keyed by its
    /// path relative to `path`.
    #[must_use]
    pub fn links(&self, path: &str) -> BTreeMap<PathBuf, PathBuf> {
        let mut links = BTreeMap::new();
        let top = self.directories().root.join(path.trim_start_matches('/'));
        Host::walk(&top, |below, path| match std::fs::read_link(path) {
            Ok(target) => {
                links.insert(below, target);
                false
            }
            Err(_) => path.is_dir(),
        });
        links
    }

    /// Calls `each` with each entry under `top` and its path relative to `top`, and descends into
    /// each entry for which `each` returns `true`.
    fn walk(top: &Path, mut each: impl FnMut(PathBuf, &Path) -> bool) {
        let top = top.to_owned();
        let mut directories = vec![top.clone()];
        while let Some(directory) = directories.pop() {
            let Ok(entries) = std::fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let below = path.strip_prefix(&top).expect("under the path").to_owned();
                if each(below, &path) {
                    directories.push(path);
                }
            }
        }
    }

    /// Returns the store in which the host's `database` keeps bodies, as stored on its disk.
    #[must_use]
    pub fn bodies(&self) -> InMemory {
        self.hosts.store(&self.name).store()
    }

    /// Returns the number of times the host's `database` read the body `hash` from its store.
    #[must_use]
    pub fn reads(&self, hash: &Hash) -> usize {
        self.hosts.store(&self.name).reads(hash)
    }

    /// Returns the serial of the declaration the host's kernel applies, or `None` if it has none.
    ///
    /// # Panics
    ///
    /// Panics if the kernel is not running.
    #[must_use]
    pub fn serial(&self) -> Option<u64> {
        self.kernel()
            .declaration()
            .map(|declaration| declaration.serial)
    }

    /// Returns the declaration stored by the host's kernel, or `None` if it has not received one.
    ///
    /// # Panics
    ///
    /// Panics if the kernel is not running.
    #[must_use]
    pub fn declaration(&self) -> Option<Declaration> {
        let kept = self.kernel().declaration();
        kept.map(|declaration| (*declaration).clone())
    }

    /// Returns the time of the host's wall clock, which its kernel, its components and, on the
    /// primary, the database read: the simulation's, skewed in a skewed simulation.
    #[must_use]
    pub fn now(&self) -> Duration {
        let clock = self.hosts.clock.skewed(self.hosts.skew(&self.name));
        wasmtime_wasi::HostWallClock::now(&clock)
    }

    /// Returns the IP addresses of the host's machine, which are also the addresses of its
    /// kernel's endpoint.
    #[must_use]
    pub fn addresses(&self) -> BTreeSet<IpAddr> {
        self.hosts.addresses(&self.name)
    }

    /// Returns the host's kernel.
    fn kernel(&self) -> Kernel {
        let kernel = self.hosts.kernel(&self.name);
        kernel.unwrap_or_else(|| panic!("`{}`'s kernel does not run", self.name))
    }
}
