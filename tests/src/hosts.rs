//! [`Hosts`]: the hosts of a simulation, each a machine running a kernel that can be stopped,
//! started, lost and recreated; and [`Host`], the handle a test uses to act on one host.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use identity::{Credential, EndpointId, Names, RelayUrl, Root, SecretKey, Seed};
use kernel::{Directories, Kernel, Room};
use manifest::Class;
use net::{Loopback, Network};
use object_store::memory::InMemory;
use parking_lot::Mutex;
use schema::Name;
use schema::declaration::Declaration;
use schema::kernel::Status;
use tokio_util::task::AbortOnDropHandle;

use crate::clock::Paused;
use crate::internet::Internet;
use crate::machine::Machine;
use crate::nix::Nix;
use crate::programs::Programs;

/// The directories every host's image contains, which the release's grants refer to.
const IMAGE: [&str; 5] = [
    "nix/store",
    "nix/var/nix/gcroots",
    "proc/sys/kernel/random",
    "run/secrets",
    "var/log/locket",
];

/// The directories a Mac's image contains in addition to [`IMAGE`]: the directory that locket's
/// nix-darwin module creates for the Mac's guests, which `hypervisor` is granted.
const MAC: [&str; 1] = ["Library/Application Support/locket/guests"];

/// How often a Mac's agent looks for a guest to run.
const AGENT: Duration = Duration::from_secs(1);

/// The file on a host that contains the id of the current boot.
const BOOT_ID: &str = "proc/sys/kernel/random/boot_id";

/// The network that addresses machines installed by a person: 198.18.0.0/15, reserved by
/// RFC 2544.
const BROUGHT: Ipv4Addr = Ipv4Addr::new(198, 18, 0, 0);

/// The hosts of a simulation, and the services each one connects to.
pub(crate) struct Hosts {
    /// The simulation's directory. Each host's directory is `hosts/<host>` under it.
    pub(crate) directory: PathBuf,
    pub(crate) root: Seed<Root>,
    pub(crate) locket: Name,
    /// The locket's relay, which each host's credential contains.
    pub(crate) relay: Option<RelayUrl>,
    pub(crate) network: Network,
    /// The loopback that the kernels' iroh endpoints bind to instead of the in-memory network.
    pub(crate) loopback: Option<Loopback>,
    /// The release that every kernel loads its components from.
    pub(crate) release: PathBuf,
    pub(crate) seed: u64,
    pub(crate) clock: Paused,
    pub(crate) nix: Nix,
    pub(crate) internet: Internet,
    machines: Mutex<BTreeMap<Name, Machine>>,
    /// The store in which each host's `object` component keeps its objects, in place of its
    /// disk. It is in memory, so every read and write is ordered with the simulation's tasks.
    stores: Mutex<BTreeMap<Name, InMemory>>,
    running: Mutex<BTreeMap<Name, Kernel>>,
    /// The agent of each running Mac, which runs the Mac's guests.
    agents: Mutex<BTreeMap<Name, AbortOnDropHandle<()>>>,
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
pub(crate) struct Made {
    pub(crate) directory: PathBuf,
    pub(crate) root: Seed<Root>,
    pub(crate) locket: Name,
    pub(crate) network: Network,
    pub(crate) loopback: Option<Loopback>,
    pub(crate) release: PathBuf,
    pub(crate) seed: u64,
    pub(crate) clock: Paused,
    pub(crate) nix: Nix,
    pub(crate) vendors: Arc<crate::internet::Vendors>,
    pub(crate) relay: Option<RelayUrl>,
}

impl Hosts {
    /// Creates the hosts described by `made`, none of them running.
    pub(crate) fn new(made: Made) -> Arc<Hosts> {
        Arc::new_cyclic(|me: &Weak<Hosts>| Hosts {
            directory: made.directory,
            root: made.root,
            locket: made.locket,
            network: made.network,
            loopback: made.loopback,
            release: made.release,
            seed: made.seed,
            clock: made.clock,
            nix: made.nix,
            internet: Internet {
                vendors: made.vendors,
                hosts: me.clone(),
            },
            relay: made.relay,
            machines: Mutex::default(),
            stores: Mutex::default(),
            running: Mutex::default(),
            agents: Mutex::default(),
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
            std::fs::create_dir_all(path).expect("the host's directories are made");
        }
        directories
    }

    /// Returns the machine of `host`. The machine is created on first use, running the system of
    /// its image.
    pub(crate) fn machine(&self, host: &Name) -> Machine {
        let mut machines = self.machines.lock();
        let machine = machines.entry(host.clone()).or_insert_with(|| {
            let system = self.nix.image(host);
            Machine::new(host.clone(), system, self.me.clone())
        });
        machine.clone()
    }

    /// Returns the object store of `host`, creating it on first use.
    pub(crate) fn store(&self, host: &Name) -> InMemory {
        self.stores.lock().entry(host.clone()).or_default().clone()
    }

    /// Returns the kernel of `host`, or `None` if it is not running.
    pub(crate) fn kernel(&self, host: &Name) -> Option<Kernel> {
        self.running.lock().get(host).cloned()
    }

    /// Returns the running kernels, by host.
    pub(crate) fn running(&self) -> BTreeMap<Name, Kernel> {
        self.running.lock().clone()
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
                let endpoint = endpoint.alpns(kernel::ALPNS).bind();
                endpoint.await.expect("the endpoint binds on loopback")
            }
            None => self.network.endpoint(id, addresses),
        }
    }

    /// Returns the IP addresses of the machine of `host`. For a machine created by a vendor's
    /// stand-in, this is the address the stand-in lists for it. For a machine installed by a
    /// person, it is the address in [`BROUGHT`] whose low 17 bits are taken from the first bytes
    /// of the endpoint id derived from the host's credential.
    pub(crate) fn addresses(&self, host: &Name) -> BTreeSet<IpAddr> {
        let instance = format!("{}-{host}", self.locket);
        let listed = self.internet.vendors.google.lock().address(&instance);
        let address = listed.unwrap_or_else(|| {
            let id = EndpointId::from(self.credential(host).seed().id());
            let [a, b, c, ..] = *id.as_bytes();
            let low = u32::from_be_bytes([0, a, b, c]) & 0x1_ffff;
            IpAddr::V4(Ipv4Addr::from(u32::from(BROUGHT) | low))
        });
        BTreeSet::from([address])
    }

    /// Returns the credential of `host`, derived from the root key, with the locket's relay.
    fn credential(&self, host: &Name) -> Credential<identity::Host> {
        let names = Names {
            locket: self.locket.clone(),
            host: host.clone(),
        };
        Credential::new(&self.root, names, self.relay.clone())
    }

    /// Starts the kernel of `host` from its directories, as at boot. The kernel runs the
    /// declaration it has stored, with the host's credential.
    ///
    /// # Panics
    ///
    /// Panics if the host is already running, or if its kernel fails to start.
    pub(crate) async fn start(&self, host: &Name) {
        assert!(self.kernel(host).is_none(), "`{host}` runs");
        let credential = self.credential(host);
        let seed = credential.seed();
        let addresses = self.addresses(host);
        let endpoint = self
            .endpoint(seed.endpoint_key(), EndpointId::from(seed.id()), addresses)
            .await;
        let directories = self.directories(host);
        let guests = directories.root.join(MAC[0]);
        let platform = self.nix.stated(host);
        let darwin = platform.is_some_and(|platform| Class::from(platform) == Class::Darwin);
        let mac = MAC.iter().filter(|_| darwin);
        for path in IMAGE.iter().chain(mac) {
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
        let kernel = Kernel::host(credential, endpoint, directories)
            .release(&self.release)
            .proc(programs)
            .clock(self.clock)
            .seed(self.seed)
            .room(Room::Memory(self.store(host)))
            .internet(self.internet.clone())
            .start()
            .await
            .unwrap_or_else(|error| panic!("`{host}` does not start: {error}"));
        self.running.lock().insert(host.clone(), kernel);
        if darwin && !self.nix.guests(host).is_empty() {
            self.agent(host, guests);
        }
    }

    /// Starts the agent ([`agent`]) of the Mac `host`, whose guest directory is `guests`.
    fn agent(&self, host: &Name, guests: PathBuf) {
        let agent = AbortOnDropHandle::new(tokio::spawn(agent(self.me.clone(), guests)));
        self.agents.lock().insert(host.clone(), agent);
    }

    /// Stops the kernel of `host`, as if its machine were powered off. Returns whether it was
    /// running.
    pub(crate) async fn stop(&self, host: &Name) -> bool {
        self.agents.lock().remove(host);
        let kernel = self.running.lock().remove(host);
        match kernel {
            Some(kernel) => {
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

    /// Reboots `host` in a separate task, as a machine reboots after it has responded.
    pub(crate) fn rebooted(&self, host: &Name) {
        if let Some(hosts) = self.me.upgrade() {
            let host = host.clone();
            tokio::spawn(async move { hosts.reboot(&host).await });
        }
    }

    /// Stops `host`, empties its directories and its object store, recreates its machine, and
    /// starts it. The host then behaves as a new machine waiting for a declaration.
    pub(crate) async fn lose(&self, host: &Name) {
        self.stop(host).await;
        let directory = self.directory.join("hosts").join(host.as_str());
        std::fs::remove_dir_all(&directory).expect("the host's directory is removed");
        self.machines.lock().remove(host);
        self.stores.lock().remove(host);
        self.nix.forget(host);
        self.start(host).await;
    }

    /// Starts `host`, a machine created by a provider, if the files declare it and it is not
    /// running.
    pub(crate) async fn join(&self, host: &Name) {
        if self.nix.stated(host).is_some() && self.kernel(host).is_none() {
            self.start(host).await;
        }
    }
}

/// Runs the guests of a Mac whose guest directory is `guests`, as the Mac's agent does on a Mac
/// for which the files declare a guest. Every [`AGENT`], each guest whose file `<guest>.toml`
/// and disk `<guest>/disk.raw` exist joins as a host, as when the hypervisor boots it. Returns
/// once the hosts are dropped.
async fn agent(hosts: Weak<Hosts>, guests: PathBuf) {
    loop {
        let Some(hosts) = hosts.upgrade() else {
            return;
        };
        let entries = std::fs::read_dir(&guests).into_iter().flatten().flatten();
        let made = entries.filter_map(|entry| {
            let path = entry.path();
            let guest = path.file_stem()?.to_str()?.parse::<Name>().ok()?;
            let file = path
                .extension()
                .is_some_and(|extension| extension == "toml");
            (file && guests.join(guest.as_str()).join("disk.raw").is_file()).then_some(guest)
        });
        for guest in made.collect::<Vec<_>>() {
            hosts.join(&guest).await;
        }
        drop(hosts);
        tokio::time::sleep(AGENT).await;
    }
}

/// A host of a simulation. A test can stop, start, reboot and lose its kernel, read and write its
/// disk and object store, and read the kernel's status.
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
        let mut files = BTreeMap::new();
        self.walk(path, |below, path| {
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
        self.walk(path, |below, path| match std::fs::read_link(path) {
            Ok(target) => {
                links.insert(below, target);
                false
            }
            Err(_) => path.is_dir(),
        });
        links
    }

    /// Calls `each` with each entry under `path` in the host's root and its path relative to
    /// `path`, and descends into each entry for which `each` returns `true`.
    fn walk(&self, path: &str, mut each: impl FnMut(PathBuf, &Path) -> bool) {
        let top = self.directories().root.join(path.trim_start_matches('/'));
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

    /// Returns the store in which the host's `object` component keeps its objects, as stored on
    /// its disk.
    #[must_use]
    pub fn objects(&self) -> InMemory {
        self.hosts.store(&self.name)
    }

    /// Returns the status of the host's kernel.
    ///
    /// # Panics
    ///
    /// Panics if the kernel is not running.
    #[must_use]
    pub fn status(&self) -> Status {
        self.kernel().status()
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

    /// Returns the IP addresses of the host's machine, which are also the addresses of its
    /// kernel's endpoint.
    #[must_use]
    pub fn addresses(&self) -> BTreeSet<IpAddr> {
        self.hosts.addresses(&self.name)
    }

    /// Returns the endpoint id of the host's kernel.
    ///
    /// # Panics
    ///
    /// Panics if the kernel is not running.
    #[must_use]
    pub fn id(&self) -> EndpointId {
        self.kernel().id()
    }

    /// Returns the host's kernel.
    fn kernel(&self) -> Kernel {
        let kernel = self.hosts.kernel(&self.name);
        kernel.unwrap_or_else(|| panic!("`{}`'s kernel does not run", self.name))
    }
}
