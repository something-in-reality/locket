//! [`Hosts`]: a simulation's hosts as machines, each running a kernel that stops, starts, is lost
//! and is made.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};

use identity::{Credential, EndpointId, Names, RelayUrl, Root, SecretKey, Seed};
use kernel::{Directories, Kernel, Room};
use manifest::Class;
use net::{Loopback, Network};
use object_store::memory::InMemory;
use schema::Name;

use crate::clock::Paused;
use crate::internet::{Internet, lock};
use crate::machine::Machine;
use crate::nix::Nix;
use crate::programs::Programs;

/// The directories every host's image holds, which the release's grants name.
const IMAGE: [&str; 5] = [
    "nix/store",
    "nix/var/nix/gcroots",
    "proc/sys/kernel/random",
    "run/secrets",
    "var/log/locket",
];

/// The directories a Mac's image holds besides [`IMAGE`]: the directory locket's nix-darwin
/// module makes for the Mac's guests, which `hypervisor` is granted.
const MAC: [&str; 1] = ["Library/Application Support/locket/guests"];

/// The file of a host that holds the id of the boot it runs.
const BOOT_ID: &str = "proc/sys/kernel/random/boot_id";

/// The network a machine a person brings is addressed in: TEST-NET-2, 198.51.100.0/24, of the
/// documentation ranges.
const BROUGHT: [u8; 3] = [198, 51, 100];

/// The hosts of a simulation, and what each reaches.
pub(crate) struct Hosts {
    /// The simulation's directory: each host's under `hosts/<host>`.
    pub(crate) directory: PathBuf,
    pub(crate) root: Seed<Root>,
    pub(crate) locket: Name,
    /// The locket's relay, which each host's credential names.
    pub(crate) relay: Option<RelayUrl>,
    pub(crate) network: Network,
    /// The loopback the kernels' iroh endpoints bind on, in place of the network in memory.
    pub(crate) loopback: Option<Loopback>,
    /// The release every kernel loads its components from.
    pub(crate) release: PathBuf,
    pub(crate) seed: u64,
    pub(crate) clock: Paused,
    pub(crate) nix: Nix,
    pub(crate) internet: Internet,
    machines: Mutex<BTreeMap<Name, Machine>>,
    /// The address of each machine a person brings, by its host, given as the host first
    /// starts.
    brought: Mutex<BTreeMap<Name, IpAddr>>,
    /// The store each host's `object` keeps its objects in, as its disk does: in memory, so
    /// every read and write of it is ordered with the simulation's tasks.
    stores: Mutex<BTreeMap<Name, InMemory>>,
    running: Mutex<BTreeMap<Name, Kernel>>,
    me: Weak<Hosts>,
}

impl std::fmt::Debug for Hosts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hosts")
            .field("running", &lock(&self.running).keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// What a simulation's hosts are made of.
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
    /// Returns the hosts `made` states, none running.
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
            brought: Mutex::default(),
            stores: Mutex::default(),
            running: Mutex::default(),
            me: me.clone(),
        })
    }

    /// Returns the directories of `host`, made.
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

    /// Returns the machine of `host`, made as it is first named, running the system of its image.
    pub(crate) fn machine(&self, host: &Name) -> Machine {
        let mut machines = lock(&self.machines);
        let machine = machines.entry(host.clone()).or_insert_with(|| {
            let system = self.nix.image(host);
            Machine::new(host.clone(), system, self.me.clone())
        });
        machine.clone()
    }

    /// Returns the store of `host`'s objects, made as it is first named.
    pub(crate) fn store(&self, host: &Name) -> InMemory {
        lock(&self.stores).entry(host.clone()).or_default().clone()
    }

    /// Returns the kernel of `host`, where it runs.
    pub(crate) fn kernel(&self, host: &Name) -> Option<Kernel> {
        lock(&self.running).get(host).cloned()
    }

    /// Returns the kernels that run, by host.
    pub(crate) fn running(&self) -> BTreeMap<Name, Kernel> {
        lock(&self.running).clone()
    }

    /// Returns the endpoint of a kernel of the key `key`'s seed `id`: on loopback by iroh, which
    /// holds the addresses of loopback's interface, or on the network in memory, holding
    /// `addresses`.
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

    /// Returns the IP addresses of the machine of `host`: the public address the vendor's
    /// stand-in that made it lists of its instance, or, for a machine a person brings, the next
    /// address of [`BROUGHT`] as it first starts.
    ///
    /// # Panics
    ///
    /// Panics where a person brings more machines than [`BROUGHT`] holds.
    pub(crate) fn addresses(&self, host: &Name) -> BTreeSet<IpAddr> {
        let instance = format!("{}-{host}", self.locket);
        let google = lock(&self.internet.vendors.google);
        let listed = google.instances.get(&instance).and_then(|instance| {
            let address = &instance["networkInterfaces"][0]["accessConfigs"][0]["natIP"];
            address.as_str()?.parse().ok()
        });
        drop(google);
        let address = listed.unwrap_or_else(|| {
            let mut brought = lock(&self.brought);
            let next = u8::try_from(brought.len() + 1).expect("fewer than 255 machines brought");
            let [a, b, c] = BROUGHT;
            let next = IpAddr::V4(Ipv4Addr::new(a, b, c, next));
            *brought.entry(host.clone()).or_insert(next)
        });
        BTreeSet::from([address])
    }

    /// Starts the kernel of `host` from its directories, as at boot: it runs the declaration it
    /// kept, under its credential.
    ///
    /// # Panics
    ///
    /// Panics where the host runs, or its kernel does not start.
    pub(crate) async fn start(&self, host: &Name) {
        assert!(self.kernel(host).is_none(), "`{host}` runs");
        let names = Names {
            locket: self.locket.clone(),
            host: host.clone(),
        };
        let credential = Credential::new(&self.root, names, self.relay.clone());
        let seed = credential.seed();
        let addresses = self.addresses(host);
        let endpoint = self
            .endpoint(seed.endpoint_key(), EndpointId::from(seed.id()), addresses)
            .await;
        let directories = self.directories(host);
        let platform = self.nix.stated(host);
        let mac = platform.is_some_and(|platform| Class::from(platform) == Class::Darwin);
        let mac = MAC.iter().filter(|_| mac);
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
        lock(&self.running).insert(host.clone(), kernel);
    }

    /// Stops the kernel of `host`, as its machine powered off; returns whether it ran.
    pub(crate) async fn stop(&self, host: &Name) -> bool {
        let kernel = lock(&self.running).remove(host);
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

    /// Reboots `host` in a task of its own, as a machine reboots after it answers.
    pub(crate) fn rebooted(&self, host: &Name) {
        if let Some(hosts) = self.me.upgrade() {
            let host = host.clone();
            tokio::spawn(async move { hosts.reboot(&host).await });
        }
    }

    /// Stops `host`, empties its directories and its store of objects, makes its machine again,
    /// and starts it: a machine made again, which waits for a declaration.
    pub(crate) async fn lose(&self, host: &Name) {
        self.stop(host).await;
        let directory = self.directory.join("hosts").join(host.as_str());
        std::fs::remove_dir_all(&directory).expect("the host's directory is removed");
        lock(&self.machines).remove(host);
        lock(&self.stores).remove(host);
        self.nix.forget(host);
        self.start(host).await;
    }

    /// Starts `host`, a machine a provider made, where the files state it and it does not run.
    pub(crate) async fn join(&self, host: &Name) {
        if self.nix.stated(host).is_some() && self.kernel(host).is_none() {
            self.start(host).await;
        }
    }
}
