//! [`Hosts`]: the hosts of a simulation, each a machine running a kernel that can be stopped,
//! started, lost and recreated, and the operator's kernels beside them.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use bytes::Bytes;
use database::Database;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use http_body_util::Full;
use identity::{Credential, EndpointId, RelayUrl, Root, SecretKey, Seed};
use kernel::{Directories, Kernel};
use login::{Login, System};
use parking_lot::Mutex;
use rand::rngs::StdRng;
use rand::{RngExt as _, SeedableRng as _};
use rustls::pki_types::ServerName;
use schema::declaration::{Component, Declaration, Platform};
use schema::nix::StorePath;
use schema::{Name, native};
use tokio_rustls::TlsConnector;
use wasmtime_wasi::HostWallClock as _;

use crate::bodies::Bodies;
use crate::clock::Paused;
use crate::error::{Error, Result};
use crate::internet::{Internet, Net, OPERATOR, Reach, Vendors};
use crate::machine::Machine;
use crate::nix::Nix;
use crate::programs::Programs;
use crate::tasks::Tasks;
use crate::{acme, client};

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

/// The network on which the kernels of a simulation reach each other: in memory
/// ([`net::Network`]), or one that a caller provides.
pub trait Endpoints: Send + Sync {
    /// Binds the endpoint of a kernel with the key `key`, on a machine whose IP addresses are
    /// `addresses`.
    fn bind(
        &self,
        key: SecretKey,
        addresses: BTreeSet<IpAddr>,
    ) -> BoxFuture<'_, net::Result<net::Endpoint>>;
}

impl Endpoints for net::Network {
    fn bind(
        &self,
        key: SecretKey,
        addresses: BTreeSet<IpAddr>,
    ) -> BoxFuture<'_, net::Result<net::Endpoint>> {
        futures::future::ready(Ok(self.endpoint(key.public(), addresses))).boxed()
    }
}

/// What the kernel of a host has been seen to do with its declarations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Applied {
    /// It applied a declaration.
    Declaration {
        /// The declaration's serial.
        serial: u64,
        /// The host that the declaration makes the primary.
        primary: Name,
    },
    /// Its host lost its disk, and it started again with no declaration.
    Lost,
}

/// The hosts of a simulation, and the services each one connects to.
pub struct Hosts {
    /// The simulation's directory. Each host's directory is `hosts/<host>` under it.
    directory: PathBuf,
    root: Seed<Root>,
    locket: Name,
    endpoints: Arc<dyn Endpoints>,
    release: PathBuf,
    seed: u64,
    clock: Paused,
    skew: Duration,
    nix: Nix,
    installed: BTreeMap<Name, Installed>,
    internet: Internet,
    machines: Mutex<BTreeMap<Name, Machine>>,
    /// The store in which each host's `database` keeps bodies, in place of its disk.
    stores: Mutex<BTreeMap<Name, Bodies>>,
    /// Each running host's kernel, and the database it runs.
    running: Mutex<BTreeMap<Name, (Kernel, Database)>>,
    /// What each host's kernel has been seen to apply, in order.
    applied: Mutex<BTreeMap<Name, Vec<Applied>>>,
    tasks: Tasks,
    me: Weak<Hosts>,
}

impl std::fmt::Debug for Hosts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hosts")
            .field("running", &self.running.lock().keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// A machine that exists when a simulation begins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// Its platform.
    pub platform: Platform,
    /// The system it runs and boots.
    pub system: Option<StorePath>,
    /// Its IP addresses, if they are known.
    pub addresses: BTreeSet<IpAddr>,
}

/// The parts that a simulation's hosts are created from.
pub struct Parts {
    /// The simulation's directory, an absolute path without symbolic links, as nix resolves the
    /// path of a flake.
    pub directory: PathBuf,
    /// The locket's root key.
    pub root: Seed<Root>,
    /// The locket's name.
    pub locket: Name,
    /// The network between the kernels.
    pub endpoints: Arc<dyn Endpoints>,
    /// The release that every kernel loads its components from ([`release`](crate::release())).
    pub release: PathBuf,
    /// The seed of every random value.
    pub seed: u64,
    /// The clock, which the operator and the internet read.
    pub clock: Paused,
    /// The most that a host's wall clock is ahead of `clock`, or behind it.
    pub skew: Duration,
    /// The nix that every host and the command run.
    pub nix: Nix,
    /// The machines that exist when the simulation begins, by host. Any other host's machine is
    /// created from its image, for the platform the files give the host.
    pub installed: BTreeMap<Name, Installed>,
    /// The vendors and the ACME directory.
    pub vendors: Arc<Vendors>,
    /// The network that serves `wasi:sockets`.
    pub net: Arc<Net>,
}

impl std::fmt::Debug for Parts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Parts")
            .field("directory", &self.directory)
            .field("locket", &self.locket)
            .field("release", &self.release)
            .field("seed", &self.seed)
            .finish_non_exhaustive()
    }
}

impl Hosts {
    /// Returns how far the wall clock of `host` is ahead of the simulation's, in milliseconds,
    /// or behind it where negative: drawn from the seed and the host's name, within
    /// [`Parts::skew`], and zero if that is zero.
    ///
    /// # Panics
    ///
    /// Panics if the skew is longer than 292 million years.
    #[must_use]
    pub fn skew(&self, host: &Name) -> i64 {
        if self.skew.is_zero() {
            return 0;
        }
        let named = (host.as_str().bytes()).fold(self.seed, |seed, byte| {
            seed.rotate_left(8) ^ u64::from(byte)
        });
        let most =
            i64::try_from(self.skew.as_millis()).expect("a skew's milliseconds fit in 64 bits");
        StdRng::seed_from_u64(named ^ 0x0073_6b65_7765_6400).random_range(-most..=most)
    }

    /// Creates the hosts described by `parts`, none of them running, and serves the internet's
    /// services.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime, or if the internet of `parts` is served already.
    #[must_use]
    pub fn new(parts: Parts) -> Arc<Hosts> {
        parts
            .net
            .place(OPERATOR, BTreeSet::from([crate::internet::OPERATING]));
        let hosts = Arc::new_cyclic(|me: &Weak<Hosts>| Hosts {
            directory: parts.directory,
            root: parts.root,
            locket: parts.locket,
            endpoints: parts.endpoints,
            release: parts.release,
            seed: parts.seed,
            clock: parts.clock,
            skew: parts.skew,
            nix: parts.nix,
            installed: parts.installed,
            internet: Internet {
                vendors: parts.vendors,
                hosts: me.clone(),
                net: parts.net,
            },
            machines: Mutex::default(),
            stores: Mutex::default(),
            running: Mutex::default(),
            applied: Mutex::default(),
            tasks: Tasks::default(),
            me: me.clone(),
        });
        hosts.internet.clone().serve(&hosts.tasks);
        hosts
    }

    /// Returns the locket's name.
    #[must_use]
    pub fn locket(&self) -> &Name {
        &self.locket
    }

    /// Returns the clock, which the operator and the internet read.
    #[must_use]
    pub fn clock(&self) -> Paused {
        self.clock
    }

    /// Returns the network that serves `wasi:sockets`.
    #[must_use]
    pub fn net(&self) -> &Net {
        &self.internet.net
    }

    /// Returns the vendors and the ACME directory.
    #[must_use]
    pub fn vendors(&self) -> &Vendors {
        &self.internet.vendors
    }

    /// Returns the nix that every host and the command run.
    #[must_use]
    pub fn nix(&self) -> &Nix {
        &self.nix
    }

    /// Returns the tasks the simulation runs beside its kernels.
    #[must_use]
    pub fn tasks(&self) -> &Tasks {
        &self.tasks
    }

    /// Returns the release that every kernel loads its components from.
    #[must_use]
    pub fn release(&self) -> &Path {
        &self.release
    }

    /// Returns the directories of `host`, which exist once it has started.
    #[must_use]
    pub fn directories(&self, host: &Name) -> Directories {
        let directory = self.directory.join("hosts").join(host.as_str());
        Directories {
            root: directory.join("root"),
            state: directory.join("state"),
        }
    }

    /// Returns the operating system of `host`: macOS on a Mac of the locket, otherwise NixOS.
    pub(crate) fn system(&self, host: &Name) -> System {
        let installed = self.installed.get(host).map(|machine| machine.platform);
        let configured = || self.nix.locket().hosts.get(host).map(|host| host.platform);
        match installed.or_else(configured) {
            Some(Platform::Aarch64Darwin) => System::Darwin,
            _ => System::Nixos,
        }
    }

    /// Returns the machine of `host`. The machine is created on first use, running the system of
    /// its image if it is not one of [`Parts::installed`].
    #[must_use]
    pub fn machine(&self, host: &Name) -> Machine {
        let mut machines = self.machines.lock();
        let machine = machines.entry(host.clone()).or_insert_with(|| {
            let installed = self.installed.get(host);
            let system = installed.and_then(|machine| machine.system.as_ref());
            let (system, root) = (self.nix.booted(host, system), self.directories(host).root);
            let nixos = self.system(host) == System::Nixos;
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
    #[must_use]
    pub fn store(&self, host: &Name) -> Bodies {
        self.stores.lock().entry(host.clone()).or_default().clone()
    }

    /// Returns the kernel of `host`, or `None` if it is not running.
    #[must_use]
    pub fn kernel(&self, host: &Name) -> Option<Kernel> {
        let running = self.running.lock();
        running.get(host).map(|(kernel, _)| kernel.clone())
    }

    /// Returns the database that the kernel of `host` runs, or `None` if it is not running.
    #[must_use]
    pub fn database(&self, host: &Name) -> Option<Database> {
        let running = self.running.lock();
        running.get(host).map(|(_, database)| database.clone())
    }

    /// Records the declaration that each running kernel applies ([`Hosts::applied`]).
    pub fn observe(&self) {
        for (host, kernel) in self.running() {
            self.seen(&host, kernel.declaration().as_deref());
        }
    }

    /// Returns what each host's kernel has been seen to apply, in order: as it started, as it
    /// stopped, and at each [`Hosts::observe`].
    #[must_use]
    pub fn applied(&self) -> BTreeMap<Name, Vec<Applied>> {
        self.applied.lock().clone()
    }

    /// Records that the kernel of `host` applies `declaration`, if it applies one and it is not
    /// the one it was last seen to apply.
    fn seen(&self, host: &Name, declaration: Option<&Declaration>) {
        let Some(declaration) = declaration else {
            return;
        };
        let seen = Applied::Declaration {
            serial: declaration.serial,
            primary: declaration.database.clone(),
        };
        let mut applied = self.applied.lock();
        let applied = applied.entry(host.clone()).or_default();
        if applied.last() != Some(&seen) {
            applied.push(seen);
        }
    }

    /// Returns each system activated on each host's machine, with the wall clock's time of each
    /// activation.
    #[must_use]
    pub fn activations(&self) -> BTreeMap<Name, Vec<(Duration, StorePath)>> {
        let machines = self.machines.lock();
        let activations = machines
            .iter()
            .map(|(host, machine)| (host.clone(), machine.activations()));
        activations.collect()
    }

    /// Returns the running kernels, by host.
    #[must_use]
    pub fn running(&self) -> BTreeMap<Name, Kernel> {
        let running = self.running.lock();
        let kernels = running
            .iter()
            .map(|(host, (kernel, _))| (host.clone(), kernel.clone()));
        kernels.collect()
    }

    /// Binds the endpoint of a kernel with the key `key`, on a machine whose addresses are
    /// `addresses`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Endpoint`] if the network does not bind it.
    pub async fn endpoint(
        &self,
        key: SecretKey,
        addresses: BTreeSet<IpAddr>,
    ) -> Result<net::Endpoint> {
        let bound = self.endpoints.bind(key, addresses).await;
        bound.map_err(Error::Endpoint)
    }

    /// Returns the builder of a kernel of the operator for the locket `locket`, whose seed is
    /// `seed` and whose relay is `relay`, that runs `components` with its files in `directories`:
    /// on the simulation's network, clock and internet, with the programs of the machine
    /// `machine`, whose store's files are under `root`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Endpoint`] if its endpoint does not bind.
    pub async fn operator(
        &self,
        (machine, root): (&Name, &Path),
        (locket, seed): (Name, Seed<identity::Locket>),
        relay: Option<RelayUrl>,
        components: BTreeMap<Name, Component>,
        directories: Directories,
    ) -> Result<kernel::Builder> {
        let endpoint = self.endpoint(seed.endpoint_key(), BTreeSet::new()).await?;
        let builder = Kernel::operator(locket, seed, relay, components, endpoint, directories);
        Ok(builder
            .release(&self.release)
            .proc(self.programs(machine, root))
            .clock(self.clock)
            .seed(self.seed)
            .network(self.reach(OPERATOR))
            .ordered())
    }

    /// Returns the programs of `machine`, which is either a host or the machine the command runs
    /// on; the latter is the Mac of that name if the locket declares one. The files of the
    /// machine's store are under `root`.
    #[must_use]
    pub fn programs(&self, machine: &Name, root: &Path) -> Programs {
        Programs {
            machine: machine.clone(),
            root: root.to_owned(),
            hosts: self.me.clone(),
        }
    }

    /// Returns the IP addresses of the machine of `host`. For a machine created by a vendor's
    /// stand-in, this is the address the stand-in lists for it. For a machine installed by a
    /// person, they are those of [`Parts::installed`], or the address in 198.18.0.0/15 whose low 17
    /// bits are taken from the first bytes of the endpoint id derived from the host's credential.
    #[must_use]
    pub fn addresses(&self, host: &Name) -> BTreeSet<IpAddr> {
        let instance = format!("{}-{host}", self.locket);
        let listed = self.internet.vendors.google.lock().address(&instance);
        let installed = self.installed.get(host).map(|machine| &machine.addresses);
        if let (None, Some(known)) = (listed, installed.filter(|known| !known.is_empty())) {
            return known.clone();
        }
        let address = listed.unwrap_or_else(|| {
            let id = EndpointId::from(self.credential(host).seed().id());
            let [a, b, c, ..] = *id.as_bytes();
            let low = u32::from_be_bytes([0, a, b, c]) & 0x1_ffff;
            IpAddr::V4(Ipv4Addr::from(u32::from(INSTALLED) | low))
        });
        BTreeSet::from([address])
    }

    /// Returns the network as the place `place` reaches it.
    #[must_use]
    pub fn reach(&self, place: &str) -> Reach {
        Reach {
            net: Arc::clone(&self.internet.net),
            place: place.to_owned(),
            vendors: Arc::clone(&self.internet.vendors),
        }
    }

    /// Sends `request` over HTTPS as a client on the internet at `place` ([`Net::place`]), and
    /// returns the response: resolves the name in the request's URI, connects to the first of its
    /// addresses at which something listens, and trusts the ACME directory's CA at the current
    /// time.
    ///
    /// # Errors
    ///
    /// Returns an error if the name does not resolve, nothing listens at its addresses, the
    /// certificate is not one the CA issued for the name, or the connection fails.
    pub async fn fetch(
        &self,
        place: &str,
        request: http::Request<Bytes>,
    ) -> io::Result<http::Response<Bytes>> {
        let uri = request.uri();
        let name = uri.host().unwrap_or_default().to_owned();
        let port = uri.port_u16().unwrap_or(443);
        let addresses = self.vendors().resolve(&name)?.into_iter();
        let mut connected =
            addresses.map(|address| self.net().connect(place, SocketAddr::new(address, port)));
        let refused = || Err(io::ErrorKind::ConnectionRefused.into());
        let connection = connected.find(Result::is_ok).unwrap_or_else(refused)?;
        let trusted = client::Trusted::new(&self.vendors().acme.ca(), self.clock.now());
        let connector = TlsConnector::from(Arc::new(acme::client(Arc::new(trusted), b"http/1.1")));
        let server = ServerName::try_from(name).map_err(io::Error::other)?;
        let io = tokio::io::join(connection.received, connection.sent);
        client::exchange(connector.connect(server, io).await?, request.map(Full::new)).await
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
    /// # Errors
    ///
    /// Returns [`Error::Running`] if the host is already running, [`Error::Credential`] if the
    /// credential on its disk is not a host's, [`Error::Files`] if its files are not written, and
    /// [`Error::Endpoint`] and [`Error::Kernel`] if its kernel does not start.
    ///
    /// # Panics
    ///
    /// Never panics: the kernel is given its database.
    pub async fn start(&self, host: &Name) -> Result<()> {
        if self.kernel(host).is_some() {
            return Err(Error::Running(host.clone()));
        }
        let directories = self.directories(host);
        for path in [&directories.root, &directories.state] {
            fs_err::create_dir_all(path)?;
        }
        let path = directories.root.join(Hosts::on_disk());
        let credential = match path.exists() {
            true => Credential::read(&path).map_err(|source| Error::Credential {
                host: host.clone(),
                source,
            })?,
            false => self.credential(host),
        };
        let addresses = self.addresses(host);
        self.internet.net.place(host.as_str(), addresses.clone());
        let key = credential.seed().endpoint_key();
        let endpoint = self.endpoint(key, addresses).await?;
        for path in IMAGE {
            fs_err::create_dir_all(directories.root.join(path))?;
        }
        let boot_id = format!("{}\n", self.machine(host).state().boot_id);
        fs_err::write(directories.root.join(BOOT_ID), boot_id)?;
        self.nix.root(host, directories.root.clone())?;
        let programs = self.programs(host, &directories.root);
        let disk = Arc::new(self.store(host));
        let system = self.system(host);
        let kernel = Kernel::host(credential, endpoint, directories)
            .native(native::DATABASE, |kernel| Database::with_disk(kernel, disk))
            .native(native::LOGIN, move |kernel| {
                Login::with_system(kernel, system)
            })
            .release(&self.release)
            .proc(programs)
            .clock(self.clock.skewed(self.skew(host)))
            .seed(self.seed)
            .network(self.reach(host.as_str()))
            .ordered()
            .start()
            .await
            .map_err(|source| Error::Kernel {
                host: host.clone(),
                source,
            })?;
        let database = kernel.native::<Database>(&native::DATABASE);
        let database = database.expect("the kernel runs the database").clone();
        self.seen(host, kernel.declaration().as_deref());
        self.running.lock().insert(host.clone(), (kernel, database));
        Ok(())
    }

    /// Stops the kernel of `host`, as if its machine were powered off. Returns whether it was
    /// running.
    pub async fn stop(&self, host: &Name) -> bool {
        let kernel = self.running.lock().remove(host);
        match kernel {
            Some((kernel, _)) => {
                self.seen(host, kernel.declaration().as_deref());
                kernel.stop().await;
                true
            }
            None => false,
        }
    }

    /// Stops and starts the kernel of `host`.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Hosts::start`].
    pub async fn reboot(&self, host: &Name) -> Result<()> {
        self.stop(host).await;
        self.start(host).await
    }

    /// Reboots `host` in a task of the simulation, as a machine reboots after it has responded:
    /// stops its kernel, empties what the boot does not keep ([`Machine::empty`]), and starts the
    /// kernel.
    pub(crate) fn rebooted(&self, host: &Name) {
        if let Some(hosts) = self.me.upgrade() {
            let host = host.clone();
            self.tasks.spawn(async move {
                hosts.stop(&host).await;
                hosts.machine(&host).empty()?;
                hosts.start(&host).await
            });
        }
    }

    /// Stops `host`, empties its directories and its bodies, recreates its machine, and
    /// starts it. The host then behaves as a new machine waiting for a declaration.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Files`] if its files are not removed, and the errors of [`Hosts::start`].
    pub async fn lose(&self, host: &Name) -> Result<()> {
        self.stop(host).await;
        self.applied
            .lock()
            .entry(host.clone())
            .or_default()
            .push(Applied::Lost);
        fs_err::remove_dir_all(self.directory.join("hosts").join(host.as_str()))?;
        self.machines.lock().remove(host);
        self.stores.lock().remove(host);
        self.nix.forget(host);
        self.start(host).await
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
    async fn join(&self, host: &Name, credential: Vec<u8>) -> Result<()> {
        if self.nix.configured(host).is_none() || self.kernel(host).is_some() {
            return Ok(());
        }
        let path = self.directories(host).root.join(Hosts::on_disk());
        let directory = path.parent().expect("the credential is in a directory");
        fs_err::create_dir_all(directory)?;
        fs_err::write(&path, credential)?;
        self.start(host).await
    }
}
