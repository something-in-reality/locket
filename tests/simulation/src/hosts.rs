//! [`Hosts`]: the hosts of a simulation, each a machine running a kernel that can be stopped,
//! started, lost and recreated.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use bytes::Bytes;
use database::{Database, Storage};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use http_body_util::Full;
use identity::{Credential, EndpointId, Root, SecretKey, Seed};
use kernel::{DIRECTORY, Directories, Kernel};
use parking_lot::Mutex;
use rustls::pki_types::ServerName;
use schema::declaration::{Declaration, Platform};
use schema::nix::StorePath;
use schema::{Interface, Name, native};
use tokio_rustls::TlsConnector;
use unsafe_::{System, Unsafe};
use wasmtime::component::Linker;

use crate::clock::Paused;
use crate::error::{Error, Result};
use crate::hypervisor::Hypervisor;
use crate::internet::{Connection, Internet, Net, Reach};
use crate::logins::Logins;
use crate::machine::Machine;
use crate::nix::{Nix, below, symlink};
use crate::programs::Programs;
use crate::providers::Providers;
use crate::tasks::Tasks;
use crate::{acme, client};

/// The directories every host's image contains, which the system's components read and write.
const IMAGE: [&str; 6] = [
    "nix/store",
    "nix/var/nix/gcroots",
    "proc/sys/kernel/random",
    "run/locket",
    "run/secrets",
    "var/log/locket",
];

const BOOT_ID: &str = "proc/sys/kernel/random/boot_id";

/// The network that addresses machines installed by a person: 198.18.0.0/15, reserved by RFC 2544.
const INSTALLED: Ipv4Addr = Ipv4Addr::new(198, 18, 0, 0);

/// The network on which the kernels of a simulation reach each other: in memory ([`net::Network`]),
/// or one that a caller provides.
pub trait Endpoints: Send + Sync {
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
    Declaration { serial: u64, database: Name },
    Lost,
}

/// A line that a host's kernel output: one that a component of the host wrote, or why an instance
/// of it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub host: Name,
    pub component: Name,
    pub line: String,
}

/// The hosts of a simulation, and the services each one connects to.
pub struct Hosts {
    directory: PathBuf,
    root: Seed<Root>,
    locket: Name,
    endpoints: Arc<dyn Endpoints>,
    format: u32,
    seed: u64,
    clock: Paused,
    nix: Nix,
    storage: Storages,
    internet: Internet,
    machines: Mutex<BTreeMap<Name, Machine>>,
    hypervisors: Mutex<BTreeMap<Name, Arc<Hypervisor>>>,
    running: Mutex<BTreeMap<Name, Kernel>>,
    /// What each host's kernel has been seen to apply, in order.
    applied: Mutex<BTreeMap<Name, Vec<Applied>>>,
    lines: Arc<Mutex<Vec<Line>>>,
    tasks: Tasks,
    logins: Logins,
    me: Weak<Hosts>,
}

impl std::fmt::Debug for Hosts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hosts")
            .field("running", &self.running.lock().keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// Makes the backup of each host that is on, every hour.
async fn backing_up(hosts: Weak<Hosts>) -> Result<()> {
    loop {
        tokio::time::sleep(Duration::from_secs(60 * 60)).await;
        let Some(hosts) = hosts.upgrade() else {
            return Ok(());
        };
        for (host, _) in hosts.running() {
            hosts.machine(&host).back_up()?;
        }
    }
}

/// Returns the storage at an address, where the database keeps its log and its files, as the key that it has opens it.
pub type Storages = Arc<dyn Fn(&str, Option<&[u8]>) -> Storage + Send + Sync>;

/// The parts that a simulation's hosts are created from.
pub struct Parts {
    pub directory: PathBuf,
    pub root: Seed<Root>,
    pub locket: Name,
    pub endpoints: Arc<dyn Endpoints>,
    /// The format of the release of locket in the machines' images, and in each system that is not
    /// given another ([`Nix::bring`]).
    pub format: u32,
    pub seed: u64,
    pub clock: Paused,
    pub nix: Nix,
    pub storage: Storages,
    pub providers: Arc<Providers>,
    pub net: Arc<Net>,
}

impl std::fmt::Debug for Parts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Parts")
            .field("directory", &self.directory)
            .field("locket", &self.locket)
            .field("format", &self.format)
            .field("seed", &self.seed)
            .finish_non_exhaustive()
    }
}

impl Hosts {
    /// Creates the hosts described by `parts`, none of them running, and serves the internet's
    /// services.
    #[must_use]
    pub fn new(parts: Parts) -> Arc<Hosts> {
        let hosts = Arc::new_cyclic(|me: &Weak<Hosts>| Hosts {
            directory: parts.directory,
            root: parts.root,
            locket: parts.locket,
            endpoints: parts.endpoints,
            format: parts.format,
            seed: parts.seed,
            clock: parts.clock,
            nix: parts.nix,
            storage: parts.storage,
            internet: Internet {
                providers: parts.providers,
                hosts: me.clone(),
                net: parts.net,
            },
            machines: Mutex::default(),
            hypervisors: Mutex::default(),
            running: Mutex::default(),
            applied: Mutex::default(),
            lines: Arc::default(),
            tasks: Tasks::default(),
            logins: Logins::default(),
            me: me.clone(),
        });
        hosts.internet.clone().serve(&hosts.tasks);
        hosts.tasks.spawn(backing_up(Arc::downgrade(&hosts)));
        hosts
    }

    /// Returns the locket's name.
    #[must_use]
    pub fn locket(&self) -> &Name {
        &self.locket
    }

    /// Returns the clock, which the internet reads.
    #[must_use]
    pub fn clock(&self) -> Paused {
        self.clock
    }

    /// Returns the network that serves `wasi:sockets`.
    #[must_use]
    pub fn net(&self) -> &Net {
        &self.internet.net
    }

    /// Returns the providers and the ACME directory.
    #[must_use]
    pub fn providers(&self) -> &Providers {
        &self.internet.providers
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

    /// Returns the format of the release of locket in the system that the machine of `host` runs.
    #[must_use]
    pub fn format(&self, host: &Name) -> u32 {
        self.format_of(&self.machine(host).state().current)
    }

    pub(crate) fn format_of(&self, system: &StorePath) -> u32 {
        self.nix.format(system).unwrap_or(self.format)
    }

    /// Links the components of the system that the machine of `host` runs, as its activation does.
    fn activate(&self, host: &Name) -> io::Result<()> {
        let root = self.directories(host).root;
        let current = below(&root, &self.machine(host).state().current);
        let link = root.join(DIRECTORY);
        fs_err::create_dir_all(link.parent().expect("it is below the root"))?;
        drop(std::fs::remove_file(&link));
        symlink(&current.join(DIRECTORY), &link)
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

    pub(crate) fn system(&self, host: &Name) -> System {
        match self.nix.locket().hosts.get(host).map(|host| host.platform) {
            Some(Platform::Aarch64Darwin) => System::Darwin,
            _ => System::Nixos,
        }
    }

    /// Returns the machine of `host`.
    #[must_use]
    pub fn machine(&self, host: &Name) -> Machine {
        let mut machines = self.machines.lock();
        let machine = machines.entry(host.clone()).or_insert_with(|| {
            let (system, root) = (self.nix.booted(host), self.directories(host).root);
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

    /// Returns the hypervisor of the Mac `mac`, which has no guest on first use.
    #[must_use]
    pub fn hypervisor(&self, mac: &Name) -> Arc<Hypervisor> {
        let mut hypervisors = self.hypervisors.lock();
        let hypervisor = hypervisors.entry(mac.clone());
        let new = || Arc::new(Hypervisor::new(self.directories(mac).root));
        Arc::clone(hypervisor.or_insert_with(new))
    }

    /// Returns the kernel of `host`, or `None` if it is not running.
    #[must_use]
    pub fn kernel(&self, host: &Name) -> Option<Kernel> {
        self.running.lock().get(host).cloned()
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

    fn seen(&self, host: &Name, declaration: Option<&Declaration>) {
        let Some(declaration) = declaration else {
            return;
        };
        let seen = Applied::Declaration {
            serial: declaration.serial,
            database: declaration.database.clone(),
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

    /// Returns every line the hosts' kernels have output, in order.
    #[must_use]
    pub fn lines(&self) -> Vec<Line> {
        self.lines.lock().clone()
    }

    /// Returns how many programs of logins run, on every host.
    #[must_use]
    pub fn logins(&self) -> usize {
        self.logins.open()
    }

    /// Returns the logins of every host.
    pub(crate) fn open_logins(&self) -> &Logins {
        &self.logins
    }

    /// Returns the running kernels, by host.
    #[must_use]
    pub fn running(&self) -> BTreeMap<Name, Kernel> {
        self.running.lock().clone()
    }

    /// Binds the endpoint of a kernel with the key `key`, on a machine whose addresses are
    /// `addresses`.
    pub async fn endpoint(
        &self,
        key: SecretKey,
        addresses: BTreeSet<IpAddr>,
    ) -> Result<net::Endpoint> {
        let bound = self.endpoints.bind(key, addresses).await;
        bound.map_err(Error::Endpoint)
    }

    /// Returns the programs of `machine`, which is either a host or the machine the command runs
    /// on; the latter is the Mac of that name if the locket declares one.
    #[must_use]
    pub fn programs(&self, machine: &Name, root: &Path) -> Programs {
        Programs {
            machine: machine.clone(),
            root: root.to_owned(),
            hosts: self.me.clone(),
        }
    }

    /// Returns the IP addresses of the machine of `host`.
    #[must_use]
    pub fn addresses(&self, host: &Name) -> BTreeSet<IpAddr> {
        let instance = format!("{}-{host}", self.locket);
        let providers = self.providers().all().into_iter();
        let mut listed = providers.filter_map(|(_, provider)| provider.lock().address(&instance));
        let address = listed.next().unwrap_or_else(|| {
            let id = EndpointId::from(self.credential(host).seed().id());
            let [a, b, c, ..] = *id.as_bytes();
            let low = u32::from_be_bytes([0, a, b, c]) & 0x1_ffff;
            IpAddr::V4(Ipv4Addr::from(u32::from(INSTALLED) | low))
        });
        BTreeSet::from([address])
    }

    fn network(
        &self,
        place: &str,
    ) -> impl Fn(&mut Linker<kernel::State>, &Interface) -> wasmtime::Result<()> + use<> {
        let reach = Reach {
            net: Arc::clone(&self.internet.net),
            place: place.to_owned(),
            providers: Arc::clone(&self.internet.providers),
        };
        move |linker, interface| reach.link(linker, interface)
    }

    /// Connects the client on the internet at `place` ([`Net::place`]) to `address`.
    pub fn connect(&self, place: &str, address: SocketAddr) -> io::Result<Connection> {
        let providers = self.providers().all();
        if providers
            .iter()
            .any(|(_, provider)| !provider.lock().reaches(address))
        {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.net().connect(place, address)
    }

    /// Sends `request` over HTTPS as a client on the internet at `place` ([`Net::place`]), and
    /// returns the response: resolves the name in the request's URI, connects to the first of its
    /// addresses at which something listens, and trusts the ACME directory's CA at the current
    /// time.
    pub async fn fetch(
        &self,
        place: &str,
        request: http::Request<Bytes>,
    ) -> io::Result<http::Response<Bytes>> {
        let uri = request.uri();
        let name = uri.host().unwrap_or_default().to_owned();
        let port = uri.port_u16().unwrap_or(443);
        let addresses = self.providers().resolve(&name)?.into_iter();
        let mut connected =
            addresses.map(|address| self.connect(place, SocketAddr::new(address, port)));
        let refused = || Err(io::ErrorKind::ConnectionRefused.into());
        let connection = connected.find(Result::is_ok).unwrap_or_else(refused)?;
        let trusted = client::Trusted::new(&self.providers().acme.ca(), self.clock.now());
        let connector = TlsConnector::from(Arc::new(acme::client(Arc::new(trusted), b"http/1.1")));
        let server = ServerName::try_from(name).map_err(io::Error::other)?;
        let stream = connector.connect(server, connection.io).await?;
        client::exchange(stream, request.map(Full::new)).await
    }

    fn credential(&self, host: &Name) -> Credential<identity::Host> {
        self.nix.locket().credential(&self.root, host)
    }

    fn on_disk() -> &'static Path {
        let path = Path::new(Credential::<identity::Host>::PATH);
        path.strip_prefix("/")
            .expect("the credential's path is absolute")
    }

    /// Starts the kernel of `host` from its directories, as at boot.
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
        if self.system(host) == System::Nixos {
            // As systemd makes it.
            fs_err::create_dir_all(directories.root.join("run/systemd/system"))?;
        }
        let boot_id = format!("{}\n", self.machine(host).state().boot_id);
        fs_err::write(directories.root.join(BOOT_ID), boot_id)?;
        self.nix.root(host, directories.root.clone())?;
        self.activate(host)?;
        let programs = self.programs(host, &directories.root);
        let (lines, writer) = (Arc::clone(&self.lines), host.clone());
        let output = move |component: &Name, line: &str| {
            lines.lock().push(Line {
                host: writer.clone(),
                component: component.clone(),
                line: line.to_owned(),
            });
        };
        let system = self.system(host);
        let storage = Arc::clone(&self.storage);
        let kernel = Kernel::host(credential, endpoint, directories)
            .native(native::DATABASE, move |kernel| {
                Database::reaching(kernel, move |address, key| Ok(storage(address, key)))
            })
            .native(native::UNSAFE, move |kernel| {
                Unsafe::with(kernel, programs, system)
            })
            .output(output)
            .clock(self.clock)
            .seed(self.seed)
            .network(self.network(host.as_str()))
            .ordered()
            .start()
            .await
            .map_err(|source| Error::Kernel {
                host: host.clone(),
                source,
            })?;
        self.seen(host, kernel.declaration().as_deref());
        self.running.lock().insert(host.clone(), kernel);
        Ok(())
    }

    /// Stops the kernel of `host`, as if its machine were powered off.
    pub async fn stop(&self, host: &Name) -> bool {
        let kernel = self.running.lock().remove(host);
        match kernel {
            Some(kernel) => {
                self.seen(host, kernel.declaration().as_deref());
                kernel.stop().await;
                true
            }
            None => false,
        }
    }

    /// Stops and starts the kernel of `host`.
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

    /// Stops `host`, empties its directories, recreates its machine, and starts it.
    pub async fn lose(&self, host: &Name) -> Result<()> {
        self.deleted(host).await?;
        self.start(host).await
    }

    /// Stops `host`, and empties its directories, its bodies and its machine, as when its machine
    /// is deleted, and does the same to each guest that it runs.
    pub(crate) async fn deleted(&self, host: &Name) -> Result<()> {
        let guests = self.hypervisor(host).guests().into_keys();
        for guest in guests.filter_map(|guest| guest.parse().ok()) {
            if self.machines.lock().contains_key(&guest) {
                Box::pin(self.deleted(&guest)).await?;
            }
        }
        self.hypervisors.lock().remove(host);
        self.machine(host).off();
        self.stop(host).await;
        self.applied
            .lock()
            .entry(host.clone())
            .or_default()
            .push(Applied::Lost);
        fs_err::remove_dir_all(self.directory.join("hosts").join(host.as_str()))?;
        self.machines.lock().remove(host);
        self.nix.forget(host);
        Ok(())
    }

    /// Has the kernel of `host` read the components of the system that the machine runs now, in a task
    /// of the simulation, as a switch does. The kernel of `another` release starts instead.
    pub(crate) fn switched(&self, host: &Name, another: bool) {
        if let Some(hosts) = self.me.upgrade() {
            let host = host.clone();
            self.tasks.spawn(async move {
                let Some(kernel) = hosts.kernel(&host) else {
                    return Ok(());
                };
                if another {
                    drop(kernel);
                    hosts.stop(&host).await;
                    return hosts.start(&host).await;
                }
                hosts.activate(&host)?;
                Ok(kernel.reload()?)
            });
        }
    }

    /// Turns the machine of `host` on, or off, in a task of the simulation, as the provider does that
    /// runs it.
    pub(crate) fn powered(&self, host: &Name, on: bool) {
        if let Some(hosts) = self.me.upgrade() {
            let host = host.clone();
            self.tasks.spawn(async move {
                match on {
                    true => hosts.machine(&host).boot().await,
                    false => {
                        hosts.stop(&host).await;
                        Ok(())
                    }
                }
            });
        }
    }

    /// Deletes the machine of `host` in a task of the simulation, as the provider does that ran it.
    pub(crate) fn discarded(&self, host: &Name) {
        if let Some(hosts) = self.me.upgrade() {
            let host = host.clone();
            self.tasks.spawn(async move { hosts.deleted(&host).await });
        }
    }

    pub(crate) fn joined(&self, host: &Name, credential: Vec<u8>) {
        if let Some(hosts) = self.me.upgrade() {
            let host = host.clone();
            self.tasks
                .spawn(async move { hosts.join(&host, credential).await });
        }
    }

    /// Starts `host`, a machine created with `credential` on its ESP, if the files declare it and
    /// it is not running.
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
