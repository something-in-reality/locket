//! [`World`]: one locket, its machines, its providers and its network, and everything that a test
//! does to them or sees of them. All that is locket's own about it stays inside.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use database::Storage;
use database::faults::{Faults, Faulty};
use futures::future::{BoxFuture, FutureExt as _};
use futures::stream::TryStreamExt as _;
use identity::{EndpointId, SecretKey};
use iroh::EndpointAddr;
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use object_store::memory::InMemory;
use object_store::path::Path as Location;
use object_store::{ObjectMeta, ObjectStore as _, ObjectStoreExt as _};
use schema::certificate::Certificate;
use schema::database::{Hash, Next, Page, Pages, Read, Start};
use schema::declaration::{Declaration, Envelope, Signed};
use schema::kernel::{Declare, State, Status};
use schema::nix::StorePath;
use schema::resource::{Resource, Stage};
use schema::{Event, Name, TopicName, native};
use seal::{Recipients, Sealed, recipient};
use serde_json::{Value, json};
use simulation::acme::{Directory, First};
use simulation::providers::{Failing, Provider as _};
use simulation::{Applied, Connection, Endpoints, Hosts, Hypervisor, Paused, Providers, Storages};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::time::Instant;
use tokio_rustls::rustls;

use crate::command::{Command, Ran};
use crate::files::{App, CLOUD, Files, HOSTS, Host, LAPTOP, Port, SPARE, USER, VM, ZONE};
use crate::life::LONG;
use crate::mistakes::Mistake;
use crate::nix::{self, Evaluated};
use crate::notes::Shown;
use crate::sealing;

/// The time at which a world begins: 2026-01-01T00:00:00Z.
const EPOCH: Duration = Duration::from_secs(1_767_225_600);

const PHONE: &str = "phone";

/// The address of the clients.
const PHONES: IpAddr = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 7));

const PATIENCE: Duration = Duration::from_secs(10);

/// The machines that a person installs.
const INSTALLED: [&str; 2] = [LAPTOP, VM];

/// The records of the zone before the locket was: two that the owner wrote by hand, and one with the
/// mark of another locket.
const BY_HAND: [(&str, &str, &str, bool); 3] = [
    ("A", "old.example.org", "192.0.2.1", false),
    ("CNAME", "blog.example.org", "elsewhere.example.net", false),
    ("A", "another.example.org", "192.0.2.2", true),
];

/// A repository that the owner made by hand.
pub(crate) const REPOSITORY: &str = "by-hand";

/// A guest that the owner made by hand, and its file.
const MADE: (&str, &str) = ("mine", "sound = { input = false }\n");

/// What carries the hosts' messages to each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Over {
    /// A network in memory, which can be cut, delays and loses.
    Memory,
    /// iroh, on this machine's loopback address, in real time.
    Iroh,
}

/// The endpoints of [`Over::Iroh`], and where each is found.
#[derive(Debug, Default)]
struct Loopback(MemoryLookup);

impl Endpoints for Loopback {
    fn bind(
        &self,
        key: SecretKey,
        addresses: BTreeSet<IpAddr>,
    ) -> BoxFuture<'_, net::Result<net::Endpoint>> {
        async move {
            let builder = iroh::Endpoint::builder(presets::Minimal).secret_key(key);
            let builder = builder.clear_ip_transports().address_lookup(self.0.clone());
            let builder = builder
                .bind_addr((Ipv4Addr::LOCALHOST, 0))
                .expect("an address");
            let builder = (addresses.iter())
                .fold(builder, |it, ip| it.external_addr(SocketAddr::new(*ip, 1)));
            let bound = builder.bind().await;
            let endpoint = bound.map_err(|error| net::Error::Bind(error.into()))?;
            let port = endpoint.bound_sockets()[0].port();
            let here = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
            self.0
                .set_endpoint_info(EndpointAddr::new(endpoint.id()).with_ip_addr(here));
            Ok(net::Endpoint::iroh(endpoint))
        }
        .boxed()
    }
}

/// A locket in its world.
pub(crate) struct World {
    pub(crate) seed: u64,
    pub(crate) command: Command,
    files: Evaluated,
    broken: RefCell<BTreeSet<(String, u32)>>,
    /// The files that each machine was last installed with.
    first: RefCell<BTreeMap<String, Files>>,
    declarations: RefCell<BTreeMap<u64, Declaration>>,
    hosts: Arc<Hosts>,
    /// The locket's storage, and what goes wrong with it.
    bucket: InMemory,
    buckets: Buckets,
    faults: Arc<Faults>,
    network: net::Network,
    directory: tempfile::TempDir,
    pub(crate) began: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Seen {
    /// The declaration that it follows, if it has one: its serial, and the files that it says, but
    /// for the other user's secret.
    pub(crate) follows: Option<(u64, Files)>,
    pub(crate) runs: Option<u32>,
    /// The revision of the configuration that it keeps, unless it switches to another.
    pub(crate) keeps: Option<u32>,
    pub(crate) boots: u32,
    /// Whether a boot of what it runs was confirmed. If its power goes before, it may start with what it
    /// ran before that.
    pub(crate) settled: bool,
    /// How many disks it has lost, with its machine or without.
    pub(crate) lost: usize,
}

impl Seen {
    pub(crate) fn serial(&self) -> Option<u64> {
        self.follows.as_ref().map(|(serial, _)| *serial)
    }

    /// Returns what the declaration that this host follows says of `host`.
    pub(crate) fn declared(&self, host: &str) -> Option<&Host> {
        self.follows.as_ref()?.1.hosts.get(host)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Answer {
    Ok(String),
    Refused(u16, String),
    /// No connection, no certificate of that name, or no answer in time.
    None(String),
}

/// Has a service that receives it, in one read, reset the connection.
pub(crate) const BREAK: &[u8] = b"reset this connection";

/// Writes `port` and then every byte that arrives on `connection` back to it.
async fn echoed(mut connection: Connection, port: u16) -> io::Result<()> {
    connection.io.write_u16(port).await?;
    let mut read = [0; 1 << 10];
    loop {
        let read = match connection.io.read(&mut read).await? {
            0 => return Ok(()),
            length => &read[..length],
        };
        let until = read.windows(BREAK.len()).position(|sent| sent == BREAK);
        let back = until.map_or(read, |until| &read[..until]);
        connection.io.write_all(back).await?;
        if until.is_some() {
            connection.reset.cancel();
            return Ok(());
        }
    }
}

impl World {
    /// Creates the world of `seed`, in which `files` are written, and the machines that a person
    /// installs run them and reach each other `over` a network. No machine of a provider exists yet.
    /// The machines' images have the release of locket whose components `before` is, if it is
    /// given.
    pub(crate) async fn new(seed: u64, files: Files, over: Over, before: Option<&Path>) -> World {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().canonicalize().expect("its path");
        let written = path.join("files");
        std::fs::create_dir_all(&written).expect("the files' directory");
        std::fs::write(written.join("locket.nix"), "{ }\n").expect("written");
        std::fs::write(written.join("flake.nix"), "{ }\n").expect("written");
        let root = || schema::test::root(seed);
        root().write_new(path.join("key")).expect("the key");
        let acme = Directory::new(First::Lasting, &root(), EPOCH);
        let net = Arc::new(simulation::Net::default());
        net.place(PHONE, BTreeSet::from([PHONES]));
        let network = net::Network::new(seed);
        let bucket = InMemory::new();
        let roots = acme.ca_pem();
        let providers = Arc::new(Providers::new(seed, acme));
        let buckets = Buckets::default();
        let first = (files.storage.clone(), bucket.clone());
        let (storage, faults) = storages(first, Arc::clone(&buckets), Arc::clone(&providers));
        let secret = files.secret.clone();
        let files = Files {
            secret: None,
            ..files
        };
        let components = nix::workspace("target/components");
        let first = before.map_or(components, Path::to_owned);
        let files = Evaluated::new(files, roots, first);
        let began = Instant::now();
        let hosts = Hosts::new(simulation::Parts {
            directory: path.clone(),
            root: root(),
            locket: nix::NAME.parse().expect("a name"),
            endpoints: match over {
                Over::Memory => Arc::new(network.clone()),
                Over::Iroh => Arc::new(Loopback::default()),
            },
            format: 0,
            seed,
            clock: Paused::new(EPOCH),
            nix: simulation::Nix::new(written.clone(), Arc::new(files.clone())),
            storage,
            providers,
            net,
        });
        let other = format!("locket {}", root().child(&name("other")).id().to_z32());
        for (kind, hostname, content, marked) in BY_HAND {
            let mark = marked.then_some(other.as_str());
            (hosts.providers().cloudflare.lock()).add(kind, hostname, content, mark);
        }
        (hosts.providers().github.lock().owner()).add(REPOSITORY, false);
        let command = Command {
            hosts: Arc::clone(&hosts),
            key: path.join("key"),
            files: written,
            evaluated: files.clone(),
        };
        let world = World {
            seed,
            command,
            files,
            broken: RefCell::default(),
            declarations: RefCell::default(),
            first: RefCell::default(),
            hosts,
            bucket,
            buckets,
            faults,
            network,
            directory,
            began,
        };
        world.tokens().await;
        world.seal(secret).await;
        for host in INSTALLED {
            world.install(host).await;
        }
        world
    }

    // The files.

    /// Returns the files that `host` was last installed with, but for the other user's secret: its first ones, which
    /// it runs until another host hands it what is deployed.
    pub(crate) fn first(&self, host: &str) -> Option<Files> {
        self.first.borrow().get(host).cloned()
    }

    pub(crate) fn files(&self) -> Files {
        self.files.files().clone()
    }

    pub(crate) async fn edit(&self, edit: impl FnOnce(&mut Files)) {
        let mut files = self.files();
        edit(&mut files);
        self.seal(files.secret.clone()).await;
        for (host, Host { revision, .. }) in &files.hosts {
            let (system, derivation) = nix::system(&files, host);
            self.hosts.nix().boot(&system, nix::boots(*revision));
            if let format @ 1.. = revision / nix::RELEASED {
                self.hosts.nix().bring(&system, format);
            }
            if self.broken.borrow().contains(&(host.clone(), *revision)) {
                self.hosts.nix().fail(&derivation);
            }
        }
        *self.files.files() = files;
        self.tokens().await;
    }

    /// Seals the token of each provider with an account in the files, and the key of their bucket, where it has none
    /// yet, and removes the folder of any other.
    async fn tokens(&self) {
        let tokens = self.hosts.providers().tokens(&self.hosts.nix().locket());
        let folders = std::fs::read_dir(self.command.files.join("accounts"));
        for folder in folders.into_iter().flatten().flatten() {
            let name = folder.file_name();
            if !tokens
                .iter()
                .any(|(provider, _)| *provider.to_string() == *name)
            {
                std::fs::remove_dir_all(folder.path()).expect("the folder is removed");
            }
        }
        for (provider, token) in tokens {
            let path = format!("accounts/{provider}/token.secret");
            if !self.command.files.join(&path).exists() {
                let sealed = self.command.seal(LAPTOP, &path, &token).await;
                assert_eq!(sealed.code, 0, "a token is sealed: {sealed:?}");
            }
        }
        let key = self.command.files.join(nix::KEY);
        match self.files().storage.starts_with("gs://") {
            true if !key.exists() => self.seal_key().await,
            false if key.exists() => std::fs::remove_file(key).expect("the key is removed"),
            _ => {}
        }
    }

    /// Seals the key that the bucket of Google's takes.
    pub(crate) async fn seal_key(&self) {
        let key = self.stand_ins().google_cloud.lock().storage_key.clone();
        let sealed = self.command.seal(LAPTOP, nix::KEY, &key).await;
        assert_eq!(sealed.code, 0, "the key is sealed: {sealed:?}");
    }

    /// Writes the other user's secret among the files, sealed, or removes it.
    async fn seal(&self, secret: Option<String>) {
        if secret == self.files().secret {
            return;
        }
        let file = self.command.files.join(nix::SECRET);
        drop(std::fs::remove_file(file));
        if let Some(secret) = &secret {
            let sealed = self.command.seal(LAPTOP, nix::SECRET, secret).await;
            assert_eq!(sealed.code, 0, "a secret is sealed: {sealed:?}");
        }
        self.files.files().secret = secret;
    }

    /// Makes `mistake` in the files, or none, in place of the one that is there.
    pub(crate) async fn mistake(&self, mistake: Option<Mistake>) {
        let sealed = |of: Option<Mistake>| of.map_or(&[][..], |of| of.sealed);
        for file in sealed(self.files.mistake().take()) {
            std::fs::remove_file(self.command.files.join(file)).expect("it was sealed");
        }
        for file in sealed(mistake) {
            let sealed = self.command.seal(LAPTOP, file, "value").await;
            assert_eq!(sealed.code, 0, "a secret is sealed: {sealed:?}");
            if let Some(other) = mistake.and_then(|mistake| mistake.other) {
                let other = schema::test::root(self.seed).child(&name(other));
                let recipients = Recipients {
                    locket: recipient(&other),
                    hosts: BTreeMap::new(),
                };
                let sealed = sealing::seal(&recipients, b"value", &BTreeSet::new());
                let sealed = sealed.expect("no reader lacks a recipient");
                let sealed = sealed.as_bytes();
                std::fs::write(self.command.files.join(file), sealed).expect("it was sealed");
            }
        }
        *self.files.mistake() = mistake;
    }

    pub(crate) fn evaluations(&self) -> usize {
        self.files.evaluations()
    }

    // What an owner sees.

    /// Returns what is seen of `host`, or `None` while it is off.
    pub(crate) fn seen(&self, host: &str) -> Option<Seen> {
        self.look();
        let name = name(host);
        let kernel = self.hosts.kernel(&name)?;
        let state = self.hosts.machine(&name).state();
        Some(Seen {
            follows: (kernel.declaration()).map(|declaration| {
                (
                    declaration.serial,
                    Files {
                        abroad: self.files().abroad,
                        ..said(&declaration)
                    },
                )
            }),
            runs: nix::revision(&state.current),
            keeps: (!self.hosts.machine(&name).switches())
                .then_some(&state.kept)
                .and_then(nix::revision),
            boots: state.boots,
            settled: self.hosts.machine(&name).settled(),
            lost: self.hosts.applied().get(&name).map_or(0, |applied| {
                let lost = applied.iter().filter(|applied| **applied == Applied::Lost);
                lost.count()
            }),
        })
    }

    /// Returns the components that the declaration of the laptop places, each with the secrets that open
    /// for it: a secret's name and its host.
    pub(crate) fn components(&self) -> BTreeMap<String, BTreeSet<(String, String)>> {
        let kernel = self.hosts.kernel(&name(LAPTOP));
        let declaration = kernel.and_then(|kernel| kernel.declaration());
        let components = declaration.map(|it| it.components.clone());
        let components = components.unwrap_or_default().into_iter();
        let locket = schema::test::root(self.seed).child(&name(nix::NAME));
        let opens = |host: &Name, component: &Name, sealed: Vec<u8>| {
            let path = schema::Path {
                host: host.clone(),
                component: Some(component.clone()),
            };
            let sealed = Sealed::try_from(sealed);
            let opened = sealed.and_then(|sealed| sealed.open_for(&locket.child(host), &path));
            opened.is_ok()
        };
        let opens = components.map(|(name, component)| {
            let mut items = BTreeSet::new();
            for (item, on) in component.sealed {
                for (host, sealed) in on.0 {
                    if opens(&host, &name, sealed) {
                        items.insert((item.clone(), host.to_string()));
                    }
                }
            }
            (name.to_string(), items)
        });
        opens.collect()
    }

    /// Returns the serial of each declaration that each host has followed since it last lost its
    /// disk, in order.
    pub(crate) fn followed(&self) -> BTreeMap<String, Vec<u64>> {
        self.look();
        let hosts = self.hosts.applied().into_iter();
        let hosts = hosts.map(|(host, applied)| {
            let kept = applied.rsplit(|applied| *applied == Applied::Lost).next();
            let serials = kept
                .into_iter()
                .flatten()
                .filter_map(|applied| match applied {
                    Applied::Declaration { serial, .. } => Some(*serial),
                    Applied::Lost => None,
                });
            (host.to_string(), serials.collect())
        });
        hosts.collect()
    }

    pub(crate) fn look(&self) {
        match self.hosts.tasks().reap() {
            // The host was turned on while it restarted.
            Ok(()) | Err(simulation::Error::Running(_)) => {}
            Err(error) => panic!("the simulation fails: {error}"),
        }
        self.hosts.observe();
        for kernel in self.hosts.running().into_values() {
            if let Some(declaration) = kernel.declaration() {
                let mut declarations = self.declarations.borrow_mut();
                let declarations = declarations.entry(declaration.serial);
                declarations.or_insert_with(|| (*declaration).clone());
            }
        }
    }

    /// Returns each line that a component wrote on a host, with the component and the host.
    pub(crate) fn log(&self) -> Vec<String> {
        let lines = self.hosts.lines().into_iter();
        let lines = lines.map(|line| format!("{}@{}: {}", line.component, line.host, line.line));
        lines.collect()
    }

    /// Returns whether `text` is in the locket's storage, or in a line that a component wrote.
    pub(crate) async fn records(&self, text: &str) -> bool {
        for object in self.objects(None).await {
            let object = self.bucket.get(&object).await.expect("an object");
            let bytes = object.bytes().await.expect("its bytes");
            if bytes
                .windows(text.len())
                .any(|part| part == text.as_bytes())
            {
                return true;
            }
        }
        self.log().iter().any(|line| line.contains(text))
    }

    /// Returns what the world has written: the bytes of each file of the hosts and of the person, and the length of each
    /// object of the locket's storage, in which SlateDB notes the system's time.
    pub(crate) async fn written(&self) -> BTreeMap<String, Vec<u8>> {
        let mut written = BTreeMap::new();
        let mut unread = vec![self.directory.path().to_owned()];
        while let Some(directory) = unread.pop() {
            for entry in std::fs::read_dir(&directory).expect("a directory") {
                let entry = entry.expect("an entry");
                let kind = entry.file_type().expect("its type");
                if kind.is_dir() {
                    unread.push(entry.path());
                } else if kind.is_file() {
                    let path = entry.path();
                    let name = path
                        .strip_prefix(self.directory.path())
                        .expect("it is below");
                    let bytes = std::fs::read(&path).expect("a file");
                    written.insert(name.display().to_string(), bytes);
                }
            }
        }
        for object in self.objects(None).await {
            let bytes = self.bucket.get(&object).await.expect("an object").bytes();
            let length = bytes.await.expect("its bytes").len();
            written.insert(
                format!("the storage: {object}"),
                length.to_le_bytes().into(),
            );
        }
        written
    }

    /// Returns the objects of the locket's storage in `folder`.
    async fn objects(&self, folder: Option<&str>) -> Vec<Location> {
        let objects = self.bucket.list(folder.map(Location::from).as_ref());
        let objects: Vec<ObjectMeta> = objects.try_collect().await.expect("listed");
        objects.into_iter().map(|object| object.location).collect()
    }

    pub(crate) fn file(&self, host: &str, path: &str) -> Option<String> {
        let root = self.hosts.directories(&name(host)).root;
        std::fs::read_to_string(root.join(path.trim_start_matches('/'))).ok()
    }

    /// Returns the URL of the relay that the endpoint of `host` uses beside iroh's.
    pub(crate) fn relay(&self, host: &str) -> Option<String> {
        let relay = self.network.relay(self.id(host));
        relay.map(|relay| relay.to_string())
    }

    pub(crate) fn hypervisor(&self) -> Arc<Hypervisor> {
        self.hosts.hypervisor(&name(LAPTOP))
    }

    pub(crate) fn stand_ins(&self) -> &Providers {
        self.hosts.providers()
    }

    /// Returns everything made so far, outside the hosts and on them: each resource in the providers'
    /// accounts, and the number of writes to them, builds, activations and certificates.
    pub(crate) fn made(&self) -> Made {
        let providers = self.stand_ins();
        let writes = providers.all().into_iter();
        let writes = writes
            .map(|(_, provider)| provider.lock().writes().len())
            .sum();
        let activations = self.hosts.activations().into_iter();
        Made {
            records: providers.cloudflare.lock().resources(),
            machines: providers.google_cloud.lock().resources(),
            repositories: providers.github.lock().resources(),
            guests: (self.hypervisor().guests().into_keys())
                .filter(|guest| guest != MADE.0)
                .collect(),
            writes,
            builds: self.hosts.nix().builds().len(),
            activations: activations.map(|(_, activated)| activated.len()).sum(),
            certificates: providers.acme.issued().len(),
        }
    }

    /// Returns what has been reached: a line for each thing that a host has done, or a provider has.
    pub(crate) fn reached(&self) -> BTreeSet<String> {
        self.look();
        let mut reached = BTreeSet::new();
        for (host, kernel) in self.hosts.running() {
            let state = self.hosts.machine(&host).state();
            let mut says = |what: String| {
                reached.insert(format!("{host} {what}"));
            };
            says(format!("is on, for time {}", state.boots));
            if let Some(declaration) = kernel.declaration() {
                says(format!("follows declaration {}", declaration.serial));
            }
            if let Some(system) = &state.activating {
                says(format!("activates {}", short(system)));
            }
            says(format!("runs {}", short(&state.current)));
            says(format!("boots {} from now on", short(&state.profile)));
            if self.hosts.machine(&host).switches() && state.activating.is_none() {
                says(format!("tries {}", short(&state.current)));
            }
            if state.confirmed {
                says(format!("has confirmed boot {}", state.boots));
            }
            for path in self.hosts.nix().store(&host) {
                let name = short(&path);
                if name.starts_with("system-") {
                    says(format!("has {name}"));
                }
            }
        }
        for (host, path) in self.hosts.nix().builds() {
            reached.insert(format!("{host} has built {}", short(&path)));
        }
        let made = self.made();
        reached.extend(
            made.records
                .iter()
                .map(|made| format!("the zone has {made}")),
        );
        reached.extend(
            made.machines
                .iter()
                .map(|made| format!("the cloud has {made}")),
        );
        reached.extend(
            made.guests
                .iter()
                .map(|made| format!("the laptop has {made}")),
        );
        reached.insert(format!("{} certificates are issued", made.certificates));
        reached
    }

    /// Returns what the hosts and controllers told the database, a line for each event of locket's
    /// own, with the time since the world began at which the database had it.
    pub(crate) async fn events(&self) -> Vec<(Duration, String)> {
        let events =
            self.read(|envelope: Envelope| format!("declaration {} is recorded", envelope.serial));
        let mut events = events.await;
        let statuses = self.read(|status: Status| {
            let runs = |state: &State| *state == State::Running;
            let not = status.components.iter().filter(|(_, it)| !runs(&it.state));
            let not: Vec<&str> = not.map(|(name, _)| name.as_str()).collect();
            let serial = status.serial.unwrap_or_default();
            format!(
                "{} says it runs declaration {serial}, but for {not:?}",
                status.host
            )
        });
        events.extend(statuses.await);
        let resources = self.read(|resource: Resource| {
            let does = match &resource.stage {
                Stage::Unknown => "unknown".to_owned(),
                Stage::Settled => format!("settled for {}", resource.serial),
                Stage::Making { .. } => "being made".to_owned(),
                Stage::Failing { why, .. } => format!("failing: {why}"),
                Stage::Refused { why, .. } => format!("refused: {why}"),
            };
            format!("{} is {does}", resource.key)
        });
        events.extend(resources.await);
        let certificates =
            self.read(|certificate: Certificate| format!("{} has a certificate", certificate.name));
        events.extend(certificates.await);
        events
    }

    /// Returns what `tell` says of each event of `E`'s topic, with its time since the world began.
    async fn read<E: Event>(&self, tell: impl Fn(E) -> String) -> Vec<(Duration, String)> {
        let has_user = |host: &&str| {
            let host = name(host);
            let declaration = self
                .hosts
                .kernel(&host)
                .and_then(|kernel| kernel.declaration());
            let users = declaration.and_then(|it| Some(it.hosts.get(&host)?.users.clone()));
            users.is_some_and(|users| users.iter().any(|user| user.as_str() == USER))
        };
        let from = [CLOUD, LAPTOP, VM].into_iter().find(has_user);
        let user = User {
            command: self.command.clone(),
            host: from.expect("a host that is on has the user"),
        };
        let mut pages = Pages::new(user, E::TOPIC, None, Start::All);
        let held = tokio::time::timeout(LONG, pages.held()).await;
        let held = held.expect("the database is on");
        let held = held.expect("the database answers");
        let told = held.into_iter().filter_map(|record| {
            let since = Duration::from_millis(record.time).saturating_sub(EPOCH);
            Some((since, tell(record.event().ok()??)))
        });
        told.collect()
    }

    /// Returns the records that are not the locket's, as [`Made::records`] names them.
    pub(crate) fn by_hand() -> Vec<String> {
        let records = BY_HAND.map(|(kind, name, content, _)| record(kind, name, content));
        records.into()
    }

    /// Returns whether the guest that the owner made by hand is as they made it.
    pub(crate) fn has_made(&self) -> bool {
        let (guest, config) = MADE;
        self.hypervisor().guests().get(guest).map(String::as_str) == Some(config)
    }

    pub(crate) fn address(&self) -> String {
        let addresses = self.hosts.addresses(&name(CLOUD));
        addresses
            .first()
            .map(ToString::to_string)
            .unwrap_or_default()
    }

    // The internet.

    /// Asks `method` of `https://<host><path>` from the internet.
    pub(crate) async fn ask(&self, method: http::Method, host: &str, path: &str) -> Answer {
        let request = http::Request::builder()
            .method(method)
            .uri(format!("https://{host}{path}"))
            .header(http::header::HOST, host)
            .body(Bytes::new())
            .expect("a request");
        let answer = tokio::time::timeout(PATIENCE, self.hosts.fetch(PHONE, request)).await;
        match answer {
            Ok(Ok(response)) => {
                let body = String::from_utf8_lossy(response.body()).into_owned();
                match response.status() {
                    http::StatusCode::OK => Answer::Ok(body),
                    status => Answer::Refused(status.as_u16(), body),
                }
            }
            Ok(Err(error)) => Answer::None(error.to_string()),
            Err(_) => Answer::None(format!("no answer in {PATIENCE:?}")),
        }
    }

    pub(crate) async fn get(&self, app: &str, path: &str) -> Answer {
        self.ask(http::Method::GET, &App::hostname(app), path).await
    }

    /// Writes `note` to the app `app`. Returns its position once the app acknowledges it.
    pub(crate) async fn note(&self, app: &str, note: &str) -> Option<u64> {
        let (hostname, path) = (App::hostname(app), format!("/{note}"));
        match self.ask(http::Method::PUT, &hostname, &path).await {
            Answer::Ok(position) => Some(position.parse().expect("a position")),
            Answer::Refused(..) | Answer::None(_) => None,
        }
    }

    pub(crate) async fn notes(&self, app: &str) -> Option<Shown> {
        match self.get(app, "/").await {
            Answer::Ok(shown) => Some(Shown::read(&shown)),
            Answer::Refused(..) | Answer::None(_) => None,
        }
    }

    /// Runs a program on `host` that listens on `port` of its loopback address, as a module's service
    /// does: it answers each connection with its port, then with every byte that it receives, up to
    /// [`BREAK`], where it resets the connection.
    ///
    /// # Panics
    ///
    /// Panics if the port is taken.
    pub(crate) fn serve(&self, host: &str, port: u16) {
        let listener = (self.hosts.net()).listen(host, (Ipv4Addr::LOCALHOST, port).into());
        let mut listener = listener.expect("the port is free");
        tokio::task::spawn_local(async move {
            while let Some(connection) = listener.accepted.recv().await {
                tokio::task::spawn_local(async move {
                    drop(echoed(connection, port).await);
                });
            }
        });
    }

    /// Connects to `port` of `hostname` from the internet.
    pub(crate) fn connect(&self, hostname: &str, port: u16) -> io::Result<Connection> {
        let address = self.hosts.providers().resolve(hostname)?;
        let address = address.first().expect("a name resolves to an address");
        self.hosts.connect(PHONE, (*address, port).into())
    }

    /// Returns what a client on the internet needs to trust the certificates of the world now.
    pub(crate) fn trusts(&self) -> rustls::ClientConfig {
        let ca = self.hosts.providers().acme.ca();
        let trusted = simulation::client::Trusted::new(&ca, EPOCH + self.began.elapsed());
        let mut client = simulation::acme::client(Arc::new(trusted), b"");
        client.alpn_protocols.clear();
        client
    }

    /// Returns the certificate and the key of `hostname` that `host` has for its modules, if it does.
    pub(crate) fn certificate(&self, host: &str, hostname: &str) -> Option<(String, String)> {
        let state = self.hosts.directories(&name(host)).state;
        let files = state.join("proxy/certificates").join(hostname);
        let read = |file: &str| std::fs::read_to_string(files.join(file)).ok();
        Some((read("chain.pem")?, read("key.pem")?))
    }

    /// Makes `hostname`, which no file declares, resolve to the proxy, as anyone can who has a
    /// zone.
    pub(crate) fn point(&self, hostname: &str) {
        let addresses = self.hosts.addresses(&name(CLOUD));
        self.resolves(hostname, addresses);
    }

    /// Makes `hostname` resolve to `addresses`, as whoever has its zone can.
    pub(crate) fn resolves(&self, hostname: &str, addresses: impl IntoIterator<Item = IpAddr>) {
        let mut dns = self.hosts.providers().dns.lock();
        let addresses = addresses.into_iter().collect();
        dns.names.insert(hostname.to_owned(), addresses);
    }

    /// Returns the addresses at which the site `hostname` was asked for something, in order.
    pub(crate) fn asked(&self, hostname: &str) -> Vec<IpAddr> {
        let dns = self.hosts.providers().dns.lock();
        let asked = dns.sent.iter().filter(|(name, _)| name == hostname);
        asked.map(|(_, address)| address.ip()).collect()
    }

    // What goes wrong.

    pub(crate) fn exists(&self, host: &str) -> bool {
        let known = self.followed().contains_key(host);
        let made = || {
            let made = self.made();
            [made.instances(), made.guests]
                .concat()
                .iter()
                .any(|made| made == host)
        };
        known && (host != SPARE || made())
    }

    /// Returns whether an activation runs on `host`.
    pub(crate) fn activates(&self, host: &str) -> bool {
        let state = self.hosts.machine(&name(host)).state();
        state.activating.is_some()
    }

    pub(crate) fn runs(&self, host: &str) -> bool {
        self.hosts.kernel(&name(host)).is_some()
    }

    /// Turns `host` on. It boots, and forgets what a boot does not keep.
    pub(crate) async fn start(&self, host: &str) {
        let started = self.hosts.machine(&name(host)).boot().await;
        started.unwrap_or_else(|error| panic!("`{host}` does not start: {error}"));
    }

    pub(crate) async fn stop(&self, host: &str) {
        self.hosts.machine(&name(host)).off();
        self.hosts.stop(&name(host)).await;
    }

    /// Restarts `locketd` alone on `host`, as a new release of it does. The machine keeps its files.
    pub(crate) async fn restart(&self, host: &str) {
        let started = self.hosts.reboot(&name(host)).await;
        started.unwrap_or_else(|error| panic!("`{host}` does not start: {error}"));
    }

    /// Cuts the power of `host`, once the locket's storage took `writes` more objects of it, or after
    /// a second. The host stays off.
    pub(crate) async fn cut_power(&self, host: &str, writes: usize) {
        let holds = host == CLOUD;
        if holds {
            *self.faults.left.lock() = Some(writes);
            tokio::time::sleep(Duration::from_secs(1)).await;
            self.faults.down.store(true, SeqCst);
        }
        self.stop(host).await;
        *self.faults.left.lock() = None;
        self.faults.down.store(false, SeqCst);
    }

    /// Takes the disk of `host`, and turns it on with an empty one. A person installs their own
    /// machines again.
    pub(crate) async fn lose(&self, host: &str) {
        let lost = self.hosts.lose(&name(host)).await;
        lost.unwrap_or_else(|error| panic!("`{host}` does not start again: {error}"));
        if INSTALLED.contains(&host) {
            self.stop(host).await;
            self.install(host).await;
        }
    }

    /// Takes the disk of `host`, which starts with its image and its credential alone, and nobody yet
    /// to tell it what to be.
    pub(crate) async fn blank(&self, host: &str) {
        let lost = self.hosts.lose(&name(host)).await;
        lost.unwrap_or_else(|error| panic!("`{host}` does not start again: {error}"));
    }

    /// Turns `host` off and on, with a file that says nothing where it stores its declaration.
    pub(crate) async fn damage_declaration(&self, host: &str) {
        self.stop(host).await;
        let state = self.hosts.directories(&name(host)).state;
        let stored = state.join("kernel/stored");
        assert!(stored.exists(), "`{host}` has stored a declaration");
        std::fs::write(stored, b"no declaration").expect("it is damaged");
        self.start(host).await;
    }

    /// Makes the first files of `host`. Returns their directory, and what the command says.
    pub(crate) async fn first_files(&self, host: &str) -> (PathBuf, Ran) {
        let first = self.directory.path().join("first").join(host);
        drop(std::fs::remove_dir_all(&first));
        let written = self.command.credential(host, &first).await;
        assert_eq!(written.code, 0, "the first files of `{host}`: {written:?}");
        (first, written)
    }

    /// Writes the first files of `host` to its empty disk, as a person who installs it does, and
    /// turns it on. The laptop's makes their own guest again.
    async fn install(&self, host: &str) {
        if host == LAPTOP {
            let made = self.hypervisor().write(MADE.0, Some(MADE.1));
            made.expect("the owner makes a guest");
        }
        // They name nothing outside the hosts.
        let written = Files {
            secret: None,
            records: BTreeMap::new(),
            large: false,
            accounts: BTreeMap::new(),
            ..self.files()
        };
        self.first.borrow_mut().insert(host.to_owned(), written);
        let (first, _) = self.first_files(host).await;
        let state = self.hosts.directories(&name(host)).state.join("kernel");
        std::fs::create_dir_all(&state).expect("a directory");
        let written = first.join("declarations");
        std::fs::copy(written, state.join("declarations")).expect("it is copied");
        self.start(host).await;
    }

    /// Declares on the laptop what it runs, but with the systems of the declaration of `serial`, as a later release may:
    /// this one knows no field but those that are always there ([`schema::test::later`]).
    pub(crate) async fn declare_later(&self, serial: u64) {
        let kernel = self.hosts.kernel(&name(LAPTOP)).expect("the laptop is on");
        let mut later = (*kernel.declaration().expect("a declaration")).clone();
        later.serial += 1;
        let before = self.declarations.borrow()[&serial].clone();
        for (host, declared) in &mut later.hosts {
            let system = before.hosts.get(host).and_then(|host| host.system.clone());
            declared.system = system.or(declared.system.take());
        }
        // What a host's own components call of its kernel has another major version. The rest is called from other hosts.
        for native in [native::KERNEL, native::UNSAFE] {
            let native = later.components.get_mut(&native);
            let exports = &mut native.expect("a native component").world.exports;
            *exports = exports.iter().map(schema::test::later_version).collect();
        }
        let body = schema::test::later(&later).to_string().into_bytes();
        let envelope = Envelope {
            digest: Hash::of(&body).0.to_vec(),
            ..Signed::draft(&later, None).envelope
        };
        let key = schema::test::root(self.seed).child(&name(nix::NAME));
        let envelope = envelope.sign(None, &key);
        let taken = self.hand(LAPTOP, Signed { envelope, body }).await;
        taken.expect("the host takes it");
    }

    /// Returns what the locket's storage has.
    pub(crate) fn back_up(&self) -> InMemory {
        self.bucket.fork()
    }

    /// Puts the log and its files back in the locket's storage as `backup` has them, and restarts `locketd` on
    /// every host, as a person does.
    pub(crate) async fn restore(&self, backup: &InMemory) {
        let running: Vec<&str> = HOSTS.into_iter().filter(|host| self.runs(host)).collect();
        for host in &running {
            self.stop(host).await;
        }
        for folder in ["log", "files"] {
            for object in self.objects(Some(folder)).await {
                self.bucket.delete(&object).await.expect("deleted");
            }
            copied(backup, &self.bucket, folder).await;
        }
        for host in running {
            self.start(host).await;
        }
    }

    /// Copies the log and its files from the storage at `from` to that at `to`, as a person does it with the
    /// tools of the storage.
    pub(crate) async fn copy(&self, from: &str, to: &str) {
        let [from, to] = [from, to].map(|address| storage_at(&self.buckets, address).1);
        for folder in ["log", "files"] {
            copied(&from, &to, folder).await;
        }
    }

    /// Has the locket's storage answer nothing, if `away`, or answer again; the database's host is
    /// turned off and on first.
    pub(crate) async fn unopened(&self, away: bool) {
        self.stop(CLOUD).await;
        self.faults.down.store(away, SeqCst);
        self.start(CLOUD).await;
    }

    /// Returns how many programs of logins run, on every host.
    pub(crate) fn logins(&self) -> usize {
        self.hosts.logins()
    }

    pub(crate) fn split(&self, a: &str, b: &str) {
        self.network.partition(self.id(a), self.id(b));
    }

    pub(crate) fn heal(&self, a: &str, b: &str) {
        self.network.heal(self.id(a), self.id(b));
    }

    /// Loses `percent` in a hundred messages between hosts, and delays each for up to `delay`.
    pub(crate) fn weather(&self, percent: u8, delay: Duration) {
        self.network.loss(f64::from(percent) / 100.0);
        self.network
            .delay(Duration::ZERO..delay.max(Duration::from_millis(1)));
    }

    /// Lets `rate` bytes of each stream between hosts arrive in a second, or all at once.
    pub(crate) fn rate(&self, rate: Option<u32>) {
        self.network.rate(rate);
    }

    /// Makes the providers refuse some requests, lose some answers and take their time, or, if not
    /// `failing`, work.
    pub(crate) fn providers(&self, failing: bool) {
        let failing = match failing {
            true => Failing {
                lost: 10,
                ..Failing::drawn(self.seed)
            },
            false => Failing::default(),
        };
        for (_, provider) in self.stand_ins().all() {
            provider.lock().fail(failing);
        }
    }

    /// Makes each provider take `takes` to answer a request.
    pub(crate) fn answer_in(&self, takes: Duration) {
        for (_, provider) in self.stand_ins().all() {
            let failing = Failing {
                takes,
                ..Failing::default()
            };
            provider.lock().fail(failing);
        }
    }

    /// Makes the build of `host`'s configuration at `revision`, which the files get next, fail.
    pub(crate) fn break_build(&self, host: &str, revision: u32) {
        self.broken.borrow_mut().insert((host.to_owned(), revision));
    }

    pub(crate) fn broken(&self) -> BTreeSet<(String, u32)> {
        self.broken.borrow().clone()
    }

    /// Makes the record of the derivation of `host`'s system lack its content address, for which the
    /// builder refuses it, or, if `addressed`, have it.
    pub(crate) fn record_address(&self, host: &str, addressed: bool) {
        let (_, derivation) = nix::system(&self.files(), host);
        self.hosts.nix().address(&derivation, addressed);
    }

    /// Puts the system that the files have for `host` in its store without what derives it, as a person does who
    /// installs the host with that system.
    pub(crate) fn hold_system(&self, host: &str) {
        let (system, _) = nix::system(&self.files(), host);
        let added = self.hosts.nix().add(&name(host), [system]);
        added.expect("it is added");
    }

    /// Returns whether the builder on `host` keeps the system of `of`.
    pub(crate) fn keeps_system(&self, host: &str, of: &str) -> bool {
        let root = self.hosts.directories(&name(host)).root;
        let link = format!("nix/var/nix/gcroots/locket/builder/system {of}");
        root.join(link).is_symlink()
    }

    /// Makes each activation on `host` fail, or, if not `failing`, succeed.
    pub(crate) fn break_activation(&self, host: &str, failing: bool) {
        let machine = self.hosts.machine(&name(host));
        match failing {
            true => machine.fail(),
            false => machine.succeed(),
        }
    }

    /// Begins an activation on `host` by somebody else, or ends it.
    pub(crate) fn activate_by_hand(&self, host: &str, begins: bool) {
        self.hosts.machine(&name(host)).lock(begins);
    }

    /// Leaves no room for another boot entry on `host`, or makes room.
    pub(crate) fn fill_boot(&self, host: &str, full: bool) {
        self.hosts.machine(&name(host)).fill(full);
    }

    /// Makes each backup of `host` fail, or, if not `failing`, succeed.
    pub(crate) fn break_backup(&self, host: &str, failing: bool) {
        self.hosts.machine(&name(host)).break_backup(failing);
    }

    /// Fails `unit` of `host` once, after it wrote `lines`.
    pub(crate) fn fail_unit(&self, host: &str, unit: &str, lines: &str) {
        let machine = self.hosts.machine(&name(host));
        machine.fail_unit(unit, "exit-code", lines);
    }

    /// Starts `unit` of `host`, or skips it where its conditions are not `met`.
    pub(crate) fn start_unit(&self, host: &str, unit: &str, met: bool) {
        self.hosts.machine(&name(host)).start_unit(unit, met);
    }

    /// Hands `host` the oldest declaration again, as signed as it was.
    pub(crate) async fn replay(&self, host: &str) {
        let oldest = self.declarations.borrow().values().next().cloned();
        if let Some(oldest) = oldest {
            let key = schema::test::root(self.seed).child(&name(nix::NAME));
            drop(self.hand(host, Envelope::seal(&oldest, &key)).await);
        }
    }

    /// Hands `host` a declaration newer than any, which gives a-stranger an account on each host, and
    /// which the key of another locket of the same name has signed.
    pub(crate) async fn forge(&self, host: &str) {
        let newest = self.declarations.borrow().values().last().cloned();
        if let Some(mut forged) = newest {
            forged.serial += 1;
            for host in forged.hosts.values_mut() {
                host.users
                    .insert("a-stranger".parse().expect("a user's name"));
            }
            let key = schema::test::root(!self.seed).child(&name(nix::NAME));
            drop(self.hand(host, Envelope::seal(&forged, &key)).await);
        }
    }

    /// Hands `host` `signed`, as the owner there.
    async fn hand(&self, host: &str, signed: Signed) -> schema::Result<()> {
        let declarations = vec![signed];
        let request = Declare { declarations };
        let answered = self.command.ask(USER, host, None, &request);
        answered.await.map(drop)
    }

    /// Returns the key by which the network knows `host`.
    fn id(&self, host: &str) -> EndpointId {
        let locket = schema::test::root(self.seed).child(&name(nix::NAME));
        EndpointId::from(locket.child(&name(host)).id())
    }
}

/// The database as the owner's programs on `host` read it.
#[derive(Clone)]
struct User {
    command: Command,
    host: &'static str,
}

impl Read for User {
    async fn next(
        &self,
        topic: &TopicName,
        key: Option<&str>,
        start: Start,
    ) -> schema::Result<Page> {
        let request = Next {
            topic: topic.to_string(),
            key: key.map(str::to_owned),
            start,
        };
        loop {
            match self.command.ask(USER, self.host, None, &request).await {
                Err(error) if error.is_transient() => {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                answered => return answered,
            }
        }
    }
}

/// Everything that has been made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Made {
    pub(crate) records: Vec<String>,
    pub(crate) machines: Vec<String>,
    pub(crate) repositories: Vec<String>,
    pub(crate) guests: Vec<String>,
    pub(crate) writes: usize,
    pub(crate) builds: usize,
    pub(crate) activations: usize,
    pub(crate) certificates: usize,
}

impl Made {
    pub(crate) fn instances(&self) -> Vec<String> {
        let instances = self.machines.iter();
        let named = instances.filter_map(|resource| resource.strip_prefix("instances "));
        let hosts = named.filter_map(|name| name.strip_prefix(nix::NAME)?.strip_prefix('-'));
        hosts.map(str::to_owned).collect()
    }
}

fn short(path: &StorePath) -> &str {
    path.as_str().split_once('-').map_or("", |(_, name)| name)
}

/// Returns what `declaration` says of the files, but for the other user's secret, which it has sealed, and where
/// `spare` is.
fn said(declaration: &Declaration) -> Files {
    let hosts = declaration.hosts.iter().map(|(name, host)| {
        let revision = host
            .system
            .as_ref()
            .and_then(|system| nix::revision(&system.path));
        let host = Host {
            revision: revision.unwrap_or_default(),
            users: host.users.iter().map(ToString::to_string).collect(),
        };
        (name.to_string(), host)
    });
    let apps = declaration.components.iter().filter_map(|(name, app)| {
        let on = declaration.hosts.get(app.hosts.first()?)?;
        let app = App {
            revision: nix::revision_of(name.as_str(), &on.system.as_ref()?.path)?,
            hosts: app.hosts.iter().map(ToString::to_string).collect(),
            opens: app.sealed.contains_key("token"),
        };
        Some((name.to_string(), app))
    });
    let resources = |provider| -> BTreeMap<&String, Value> {
        let made = declaration.resources.get(provider);
        let places = made.into_iter().flat_map(|made| &made.places);
        let places = places.map(|(place, resources)| {
            let resources = resources.clone().into_iter();
            (place, Value::Object(resources.collect()))
        });
        places.collect()
    };
    let zones = resources("cloudflare");
    let zone = zones
        .values()
        .flat_map(|zone| zone.as_object().expect("an object"));
    let records = zone.filter_map(|(name, values)| {
        let name = name.strip_prefix("record ")?.strip_suffix(" TXT")?;
        Some((name.to_owned(), values[0].as_str()?.to_owned()))
    });
    let ports = declaration.hosts.iter().flat_map(|(host, declared)| {
        let serve = declared.serve.iter();
        let serve = serve.filter(|(hostname, _)| Some(*hostname) != declaration.relay.as_ref());
        serve.flat_map(move |(hostname, ports)| {
            ports.iter().map(move |(public, forward)| {
                let port = Port {
                    host: host.to_string(),
                    to: forward.port,
                    tls: forward.tls.to_string(),
                    proxy: forward.proxy,
                };
                ((hostname.to_string(), *public), port)
            })
        })
    });
    let others = declaration.resources.keys().map(Name::as_str);
    let others = others.filter(|provider| !nix::OWN.contains(provider));
    let accounts = others.map(|provider| (provider.to_owned(), json!(resources(provider))));
    Files {
        hosts: hosts.collect(),
        apps: apps.collect(),
        records: records.collect(),
        ports: ports.collect(),
        secret: None,
        database: (declaration.database.iter())
            .map(ToString::to_string)
            .collect(),
        storage: (declaration.storage.iter())
            .map(|it| it.address.as_str())
            .collect(),
        relay: declaration.relay.iter().map(ToString::to_string).collect(),
        abroad: false,
        large: (declaration
            .resources
            .get("google-cloud")
            .into_iter()
            .flat_map(|made| &made.places))
        .filter_map(|(_, resources)| resources.get(&format!("machine {CLOUD}")))
        .any(|settings| settings.to_string().contains(nix::LARGE)),
        accounts: accounts.collect(),
    }
}

/// Returns a record of the zone, as [`Made::records`] names it.
pub(crate) fn record(kind: &str, name: &str, content: &str) -> String {
    format!("record \"{kind}\" \"{name}\" \"{content}\"")
}

/// Each storage of the locket with its objects, by its address.
type Buckets = Arc<Mutex<BTreeMap<String, (Storage, InMemory)>>>;

/// Returns the storage at `address`: an empty one beside the others of `buckets`, if there is none.
fn storage_at(buckets: &Buckets, address: &str) -> (Storage, InMemory) {
    let mut buckets = buckets.lock().expect("not poisoned");
    if let Some(there) = buckets.get(address) {
        return there.clone();
    }
    let (other, _) = buckets.values().next().expect("the first is there");
    let objects = InMemory::new();
    let storage = other.beside(address, Arc::new(objects.clone()));
    buckets.insert(address.to_owned(), (storage.clone(), objects.clone()));
    (storage, objects)
}

/// Returns the storages of the locket, that at the address of `first` with its objects and every other
/// empty, all of them in `buckets`, and what goes wrong with the first. A bucket is reached once Google has it, by
/// its key.
fn storages(
    (first, objects): (String, InMemory),
    buckets: Buckets,
    providers: Arc<Providers>,
) -> (Storages, Arc<Faults>) {
    let (storage, faults) = Faulty::bucket(&first, objects.clone());
    (buckets.lock().expect("not poisoned")).insert(first, (storage, objects));
    let storages = move |address: &str, key: Option<&[u8]>| {
        let opens = |bucket: &str| providers.google_cloud.lock().opens(bucket, key);
        if !address.strip_prefix("gs://").is_none_or(opens) {
            let (storage, faults) = Faulty::bucket(address, InMemory::new());
            faults.down.store(true, SeqCst);
            return storage;
        }
        storage_at(&buckets, address).0
    };
    (Arc::new(storages), faults)
}

/// Copies each object of `folder` from `from` to `to`.
async fn copied(from: &InMemory, to: &InMemory, folder: &str) {
    let objects = from.list(Some(&Location::from(folder))).try_collect();
    let objects: Vec<ObjectMeta> = objects.await.expect("listed");
    for ObjectMeta { location, .. } in objects {
        let object = from.get(&location).await.expect("an object");
        let bytes = object.bytes().await.expect("its bytes");
        to.put(&location, bytes.into()).await.expect("written");
    }
}

fn name(name: &str) -> Name {
    name.parse().expect("a name")
}

/// Returns a hostname of the zone that no file declares.
pub(crate) fn stray() -> String {
    format!("stray.{ZONE}")
}
