//! A locket in one process: [`Sim`], its hosts' kernels on a network in memory, driven by one seed
//! on tokio's paused clock, with stand-ins for what is outside the locket.
//!
//! A test states its locket as a person does, as `locket.toml`; the canonical one is [`LOCKET`],
//! whose other files are `tests/locket/`. The simulation declares it through `manifest`, as a
//! deploy states it, and hands every host the declaration signed ([`Sim::new`]); or its hosts wait
//! and the command deploys it ([`Builder::undeclared`], [`Sim::deploy`]). Everything outside the
//! locket is a stand-in, always present and typed: [`Nix`], each host's [`Machine`], the vendors'
//! APIs ([`vendors`]) and the ACME directory ([`acme`]). A test changes a stand-in's state and
//! reads what was done; it installs no program.
//!
//! Every key, the network's drops and delays, the faults, the vendors and each component's
//! randomness derive from the seed; the clock is tokio's, paused. A test runs on
//! `#[tokio::test(start_paused = true)]`; a wait is [`Sim::until`], whose deadline is [`WAIT`] of
//! simulated time. A simulation dropped while its test panics prints its seed, which
//! `LOCKET_SEED` replays.

pub mod acme;
mod clock;
pub mod guests;
mod hosts;
mod internet;
pub mod machine;
mod nix;
mod programs;
pub mod vendors;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use aws_lc_rs::digest::{SHA256, digest};
use bytes::Bytes;
use futures::{FutureExt as _, StreamExt as _};
use http_body_util::Full;
use identity::{Credential, EndpointId, Names, Root, Seed};
use kernel::{Directories, Kernel, Message};
use log::Start;
use manifest::{Evaluated, Evaluation, Keys, SecretFile};
use object_store::ObjectStoreExt as _;
use rand::rngs::StdRng;
use rand::{RngExt as _, SeedableRng as _};
use schema::declaration::{Built, Component, Declaration, Grants, Platform, Signed, Source, World};
use schema::kernel::{Diagnostic, State, Status};
use schema::log::{Item, Record};
use schema::native::{self, Request};
use schema::nix::{Build, Stage, StorePath, Switch};
use schema::object::Hash;
use schema::{Event, Name, Placement, Principal, TopicName};
use tokio_util::task::AbortOnDropHandle;

pub use expect_test::{Expect, expect};
pub use locket_cli::{Consent, Exit, Refusal};
pub use machine::{Machine, Op};
pub use nix::Nix;

use crate::acme::{ACME, Directory, First, Trusted};
use crate::clock::Paused;
use crate::hosts::{Hosts, Made};
use crate::internet::{Vendors, lock};
use crate::programs::Programs;
use crate::vendors::{Cloudflare, Github, Google, PROJECT, SERVICE_ACCOUNT_KEY};

/// The canonical locket's `locket.toml`: `laptop`, a Mac that builds; `guest`, a Linux machine
/// that builds; and `cloud`, of the roles `log`, `object` and `edge`; with the app `site` on `cloud`
/// at `example.org`. `tests/locket/` holds its other files.
pub const LOCKET: &str = include_str!("../locket/locket.toml");

/// The command's quiet: a deploy that sees nothing move for it ends unfinished.
pub const QUIET: Duration = locket_cli::QUIET;

/// The simulated time a wait holds before it fails: twice [`QUIET`], so a wait outlasts a
/// deploy's.
pub const WAIT: Duration = Duration::from_secs(2 * QUIET.as_secs());

/// The time a simulation's clocks begin at: 2026-01-01T00:00:00Z.
pub const EPOCH: Duration = Duration::from_secs(1_767_225_600);

/// The canonical app's flake reference, whose source is `tests/site` and whose build is the
/// kernel's guest `web`.
const SITE: &str = "github:example/site";

/// The directory a simulation's files are made under: the memory filesystem, as a simulation's
/// machines keep their disks in memory, so writing to one waits on no device.
const MEMORY: &str = "/dev/shm";

/// The component a ledger's lines name.
const LEDGER: &str = "ledger";

/// The host of the locket's key a stranger's machine is, which no declaration lists.
const STRANGER: &str = "stranger";

/// Returns the seeds a scenario runs for: `LOCKET_SEEDS`, comma-separated, or 1, 2 and 3.
///
/// # Panics
///
/// Panics where a seed is no number.
#[must_use]
pub fn seeds() -> Vec<u64> {
    std::env::var("LOCKET_SEEDS").map_or_else(
        |_| vec![1, 2, 3],
        |seeds| {
            let seeds = seeds.split(',').map(|seed| seed.trim().parse());
            seeds.collect::<Result<_, _>>().expect("a seed is a number")
        },
    )
}

/// Runs `run` to its end on a runtime of its own, as `#[tokio::test(start_paused = true)]` runs a
/// test's, whose randomness is drawn from `seed`: the order it wakes the receivers of a channel
/// in, and the branch `select!` polls first. A simulation of `seed` run on it is a function of
/// `seed`.
///
/// # Panics
///
/// Panics where the runtime is not built.
pub fn run<T>(seed: u64, run: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .rng_seed(tokio::runtime::RngSeed::from_bytes(&seed.to_le_bytes()))
        .build()
        .expect("the runtime is built")
        .block_on(run)
}

/// The TCP ports a simulation's edge listens on: `reverse-proxy`'s HTTPS and HTTP, and the
/// relay's HTTPS and access.
#[derive(Debug, Clone, Copy)]
struct Ports {
    https: u16,
    http: u16,
    relay: u16,
    access: u16,
}

impl Ports {
    /// Returns the ports of a simulation of `seed` run by the test `test`: a function of the two,
    /// so what a test shows of them reads the same each run, and tests running at once do not
    /// share them. Each is the first port from the one drawn that no socket holds.
    ///
    /// # Panics
    ///
    /// Panics where loopback has no free port.
    fn of(seed: u64, test: &str) -> Ports {
        let drawn = digest(
            &SHA256,
            &[&seed.to_le_bytes()[..], test.as_bytes()].concat(),
        );
        let drawn: [u8; 8] = drawn.as_ref()[..8]
            .try_into()
            .expect("a digest of 32 bytes");
        let mut next = 20_000 + u16::try_from(u64::from_le_bytes(drawn) % 40_000).expect("small");
        let mut free = || {
            let port = (next..u16::MAX)
                .find(|port| TcpListener::bind((Ipv4Addr::UNSPECIFIED, *port)).is_ok())
                .expect("a free port");
            next = port + 1;
            port
        };
        Ports {
            https: free(),
            http: free(),
            relay: free(),
            access: free(),
        }
    }
}

/// Returns the directory of the workspace.
fn workspace() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// An edit of what nix evaluates of a host.
type Edit = Box<dyn FnOnce(&mut Evaluation) + Send>;

/// Builds a [`Sim`].
#[must_use]
pub struct Builder {
    locket: String,
    seed: Option<u64>,
    release: Option<Vec<String>>,
    evaluations: Vec<(Name, Edit)>,
    apps: Vec<(String, PathBuf, PathBuf)>,
    written: Vec<(String, String)>,
    acme: First,
    undeclared: bool,
    iroh: bool,
}

impl fmt::Debug for Builder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Builder")
            .field("seed", &self.seed)
            .field("release", &self.release)
            .field("acme", &self.acme)
            .field("undeclared", &self.undeclared)
            .field("iroh", &self.iroh)
            .finish_non_exhaustive()
    }
}

impl Builder {
    /// Derives every key and all randomness from `seed`; `LOCKET_SEED`, or 0, where unset.
    pub fn seed(self, seed: u64) -> Builder {
        Builder {
            seed: Some(seed),
            ..self
        }
    }

    /// Ships `components` of the release alone, and the provider of each vendor of the locket's
    /// `accounts/`; the whole release where unset.
    pub fn release(self, components: &[&str]) -> Builder {
        let components = components.iter().map(|&name| name.to_owned()).collect();
        Builder {
            release: Some(components),
            ..self
        }
    }

    /// Edits what nix evaluates of `host`: its hostnames, secrets, buckets, firewall, system.
    pub fn evaluate(
        mut self,
        host: &Name,
        edit: impl FnOnce(&mut Evaluation) + Send + 'static,
    ) -> Builder {
        self.evaluations.push((host.clone(), Box::new(edit)));
        self
    }

    /// States the app of the flake `reference`: its source, a directory holding its `world.wit`,
    /// `deps/` and any `component.toml`, and its build, the file `wasm`.
    pub fn app(
        mut self,
        reference: &str,
        source: impl Into<PathBuf>,
        wasm: impl Into<PathBuf>,
    ) -> Builder {
        self.apps
            .push((reference.to_owned(), source.into(), wasm.into()));
        self
    }

    /// Writes `contents` as the file `path` of the locket's directory before anything starts, as
    /// [`Sim::write`] does: an account's file, read as the operator's kernel starts.
    pub fn write(mut self, path: &str, contents: &str) -> Builder {
        self.written.push((path.to_owned(), contents.to_owned()));
        self
    }

    /// Issues the first certificate of each name valid as `first` states; [`First::Lasting`]
    /// where unset.
    pub fn acme(self, first: First) -> Builder {
        Builder {
            acme: first,
            ..self
        }
    }

    /// Starts each host a person brings waiting for a declaration, and each host a `machine`
    /// states once its vendor makes it; the first [`Sim::deploy`] declares.
    pub fn undeclared(self) -> Builder {
        Builder {
            undeclared: true,
            ..self
        }
    }

    /// Joins the kernels by iroh on loopback in place of the network in memory. A test of it runs
    /// on real time.
    pub fn iroh(self) -> Builder {
        Builder { iroh: true, ..self }
    }

    /// Starts the hosts and, unless undeclared, hands each the declaration of serial 1 the files
    /// state, and publishes it: each host made running its declared system and holding its apps.
    ///
    /// # Panics
    ///
    /// Panics where the release is not built (`nix/gate`'s `wasm`), the files state no
    /// declaration, or a kernel does not start.
    pub async fn start(self) -> Sim {
        let directory = tempfile::tempdir_in(MEMORY).expect("a temporary directory");
        let seed = self.seed.unwrap_or_else(|| {
            std::env::var("LOCKET_SEED").map_or(0, |seed| seed.parse().expect("a seed"))
        });
        let root = schema::test::root(seed);
        let command = directory.path().join("command");
        let files = command.join("locket");
        copy(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("locket"),
            &files,
        );
        std::fs::write(files.join("locket.toml"), &self.locket).expect("locket.toml");
        for (path, contents) in &self.written {
            written(&root, &files, path, contents);
        }
        seal_tokens(&root, &files);
        let test = std::thread::current();
        let ports = Ports::of(seed, test.name().unwrap_or_default());
        let release = directory.path().join("release");
        let nix = Nix::new(files.clone());
        let site = directory.path().join("sources/site");
        std::fs::create_dir_all(&site).expect("the site's source");
        std::fs::copy(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("site/world.wit"),
            site.join("world.wit"),
        )
        .expect("the site's world");
        nix::symlink(&workspace().join("locket/wit/deps"), &site.join("deps")).expect("deps");
        let web = workspace().join("kernel/guests/target/wasm32-wasip3/release/guest_web.wasm");
        nix.app(SITE, site, web);
        for (reference, source, wasm) in self.apps {
            nix.app(&reference, source, wasm);
        }
        for (host, edit) in self.evaluations {
            nix.evaluate(&host, edit);
        }
        let printed = nix.printed();
        let opened = locket_cli::Opened::read(&files, &printed.lockets, None);
        let relay = opened.expect("the files state a locket").locket.relay;
        let (locket, read) = printed
            .lockets
            .iter()
            .next()
            .expect("the files state a locket");
        let locket: Name = locket.parse().expect("a locket's name");
        let stated = read.stated["hosts"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let accounts = std::fs::read_dir(files.join("accounts")).expect("the accounts");
        let providers = accounts
            .flatten()
            .map(|vendor| vendor.file_name().to_string_lossy().into_owned());
        let components = self.release.map(|components| {
            let components: BTreeSet<String> = components.into_iter().chain(providers).collect();
            components.into_iter().collect::<Vec<_>>()
        });
        released(&release, components.as_deref(), ports);
        let mac = stated
            .iter()
            .find(|(_, host)| host["platform"] == "aarch64-darwin");
        let operator_machine: Name = mac
            .map_or("operator", |(name, _)| name)
            .parse()
            .expect("a name");
        let made: BTreeSet<Name> = stated
            .iter()
            .filter(|(_, host)| !host["machine"].is_null())
            .filter_map(|(name, _)| name.parse().ok())
            .collect();
        let every: Vec<Name> = stated.keys().filter_map(|name| name.parse().ok()).collect();
        let vendors = Arc::new(Vendors {
            cloudflare: Mutex::new(Cloudflare::default()),
            google: Mutex::new(Google::default()),
            github: Mutex::new(Github::default()),
            acme: Arc::new(Directory::new(self.acme, vec![ports.https])),
        });
        let loopback = self.iroh.then(net::Loopback::default);
        let hosts = Hosts::new(Made {
            directory: directory.path().to_owned(),
            root: schema::test::root(seed),
            locket: locket.clone(),
            network: net::Network::new(seed),
            loopback,
            release: release.clone(),
            seed,
            clock: Paused::new(EPOCH),
            nix: nix.clone(),
            vendors: Arc::clone(&vendors),
            declared: !self.undeclared,
            relay: relay.clone(),
        });
        nix.root(&operator_machine, command.clone());
        let operator = operator(&hosts, &root, &files, &operator_machine, &command).await;
        // The images a deploy realises, where a provider of the release reads them.
        let images = command.join("state/operator/images");
        if images.is_dir() {
            let disk = vendors::frame(&vendors::disk());
            for platform in [Platform::Aarch64Linux, Platform::X86_64Linux] {
                std::fs::write(images.join(manifest::image(platform)), &disk).expect("an image");
            }
        }
        let sim = Sim {
            seed,
            root,
            locket,
            hosts,
            files,
            command,
            operator_machine,
            operator,
            declared: Mutex::new(None),
            ports,
            vendors,
            directory,
        };
        if self.undeclared {
            for host in every.iter().filter(|host| !made.contains(*host)) {
                sim.hosts.start(host).await;
            }
        } else {
            let declaration = sim.stated();
            for host in &every {
                let apps = declaration.components.values();
                let apps = apps.filter(|component| component.runs_on(host.as_str()));
                let apps =
                    apps.filter_map(|component| component.built().map(|built| built.path.clone()));
                sim.hosts.nix.add(host, apps.collect::<Vec<_>>());
                sim.hosts.start(host).await;
            }
            *lock(&sim.declared) = Some(declaration.clone());
            sim.hand(sim.sign(&declaration)).await;
        }
        sim
    }
}

/// Returns the operator's kernel of the simulation, as the command starts its own: no host,
/// under the locket's key, running the components the command's kernel runs, in the state
/// directory `operator`.
async fn operator(
    hosts: &Arc<Hosts>,
    root: &Seed<Root>,
    files: &Path,
    machine: &Name,
    command: &Path,
) -> Kernel {
    let printed = hosts.nix.printed();
    let opened = locket_cli::Opened::read(files, &printed.lockets, None).expect("the files read");
    let tokens = opened.directory.tokens(root).expect("the tokens open");
    let machine = command_machine(hosts, machine, command, "operator");
    let stated = machine
        .release
        .stated()
        .expect("the release states its components");
    let given = locket_cli::given(&machine).expect("the command's directories");
    let components = manifest::command(&opened.directory.files, &stated, &tokens, &given)
        .expect("the command's components");
    let address = locket_cli::Address::from(&opened.locket);
    let operator = locket_cli::Operator::new(root, address, machine);
    operator
        .kernel(components)
        .await
        .expect("the operator's kernel starts")
}

/// Returns the machine the command runs on, `machine`, its root `command` and its kernels' state
/// in `state` under it: its programs the stand-ins', its kernels on the simulation's network.
fn command_machine(
    hosts: &Arc<Hosts>,
    machine: &Name,
    command: &Path,
    state: &str,
) -> locket_cli::Machine {
    let darwin = machine.as_str() != "operator";
    let programs = Programs {
        machine: machine.clone(),
        root: command.to_owned(),
        hosts: Arc::downgrade(hosts),
    };
    let (made, kernel_machine, root) = (Arc::clone(hosts), machine.clone(), command.to_owned());
    let kernels: locket_cli::Kernels = Arc::new(move |name, seed, _, components, directories| {
        let hosts = Arc::clone(&made);
        let programs = Programs {
            machine: kernel_machine.clone(),
            root: root.clone(),
            hosts: Arc::downgrade(&hosts),
        };
        async move {
            let endpoint = hosts
                .endpoint(seed.endpoint_key(), EndpointId::from(seed.id()))
                .await;
            let builder = Kernel::operator(name, seed, components, endpoint, directories)
                .release(&hosts.release)
                .proc(programs)
                .clock(hosts.clock)
                .seed(hosts.seed)
                .internet(hosts.internet.clone());
            anyhow::Ok(builder)
        }
        .boxed()
    });
    locket_cli::Machine {
        name: machine.to_string(),
        system: if darwin {
            "aarch64-darwin"
        } else {
            "x86_64-linux"
        }
        .to_owned(),
        proc: Arc::new(programs),
        directories: Directories {
            root: command.to_owned(),
            state: command.join("state").join(state),
        },
        release: locket_cli::Release {
            components: hosts.release.clone(),
            flake: Some("path:/locket".to_owned()),
        },
        kernels,
    }
}

/// Writes `contents` as the file `path` of the locket's directory `files`; a `.secret` is sealed
/// under `root`.
///
/// # Panics
///
/// Panics where the file is not written.
fn written(root: &Seed<Root>, files: &Path, path: &str, contents: &str) {
    let file = files.join(path);
    std::fs::create_dir_all(file.parent().expect("a file has a directory")).expect("made");
    if let Ok(sealed) = path.parse::<SecretFile>() {
        locket_cli::seal(root, files, &sealed, contents.as_bytes()).expect("the file is sealed");
    } else {
        std::fs::write(file, contents).expect("the file is written");
    }
}

/// Seals each vendor's token the canonical accounts name, under `root`, in `files`.
fn seal_tokens(root: &Seed<Root>, files: &Path) {
    let google = serde_json::json!({
        "type": "service_account",
        "client_email": format!("locket@{PROJECT}.iam.gserviceaccount.com"),
        "private_key": SERVICE_ACCOUNT_KEY,
        "token_uri": "https://oauth2.googleapis.com/token",
    });
    let tokens = [
        ("cloudflare", "cloudflare-token".to_owned()),
        ("google-cloud", google.to_string()),
        ("github", "github-token".to_owned()),
    ];
    for (vendor, token) in tokens {
        if !files.join("accounts").join(vendor).is_dir() {
            continue;
        }
        let file: SecretFile = format!("accounts/{vendor}/token.secret")
            .parse()
            .expect("a token's file");
        locket_cli::seal(root, files, &file, token.as_bytes()).expect("the token is sealed");
    }
}

/// Writes the release in `release`: each of `components` of the release `nix/gate` builds into
/// `target/components`, the whole release where `None`, with `reverse-proxy` listening on
/// loopback's `ports`, ordering certificates from the ACME directory's stand-in.
///
/// # Panics
///
/// Panics where a component is not built.
fn released(release: &Path, components: Option<&[String]>, ports: Ports) {
    let built = workspace().join("target/components");
    let names: Vec<String> = match components {
        Some(components) => components.to_vec(),
        None => release_components(),
    };
    std::fs::create_dir_all(release).expect("the release's directory");
    for name in names {
        let (from, to) = (built.join(&name), release.join(&name));
        std::fs::create_dir_all(&to).expect("the component's directory");
        for file in [locket_cli::WASM, "world.wit", "deps"] {
            nix::symlink(&from.join(file), &to.join(file))
                .unwrap_or_else(|error| panic!("`{name}` is not built: {error}"));
        }
        let text = std::fs::read_to_string(from.join(manifest::Component::FILE))
            .unwrap_or_else(|error| panic!("`{name}`'s component.toml: {error}"));
        let text = if name == "reverse-proxy" {
            edged(&text, ports)
        } else {
            text
        };
        std::fs::write(to.join(manifest::Component::FILE), text).expect("component.toml");
    }
}

/// Returns the name of each component of the release: each directory of the tree's `components/`.
///
/// # Panics
///
/// Panics where `components/` does not read.
#[must_use]
fn release_components() -> Vec<String> {
    let components = workspace().join("components");
    let entries = std::fs::read_dir(&components)
        .unwrap_or_else(|error| panic!("`{}` does not read: {error}", components.display()));
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.path().join("Cargo.toml").is_file())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Returns `reverse-proxy`'s `component.toml` `text` listening on loopback's `ports`, ordering
/// certificates from the ACME directory's stand-in.
fn edged(text: &str, ports: Ports) -> String {
    use toml::{Table, Value};
    let mut table: Table = text.parse().expect("reverse-proxy's component.toml");
    let relay = format!("127.0.0.1:{}", ports.relay);
    let settings = table
        .entry("settings")
        .or_insert_with(|| Value::Table(Table::new()));
    let settings = settings.as_table_mut().expect("a table of settings");
    for (setting, value) in [
        ("https", ports.https.to_string()),
        ("http", ports.http.to_string()),
        ("acme", acme::url("directory")),
        ("relay-https", relay.clone()),
        ("relay-access", ports.access.to_string()),
    ] {
        settings.insert(setting.to_owned(), Value::String(value));
    }
    let grants = table.get_mut("grants").and_then(Value::as_table_mut);
    let grants = grants.expect("reverse-proxy's grants");
    grants.insert(
        "http".to_owned(),
        Value::Array(vec![Value::String(ACME.to_owned())]),
    );
    let sockets = grants.get_mut("sockets").and_then(Value::as_table_mut);
    let sockets = sockets.expect("reverse-proxy's sockets");
    let names = |names: &[&str]| {
        Value::Array(
            names
                .iter()
                .map(|&name| Value::String(name.to_owned()))
                .collect(),
        )
    };
    sockets.insert("listen".to_owned(), names(&["http", "https"]));
    sockets.insert("connect".to_owned(), names(&[&relay]));
    toml::to_string(&table).expect("TOML")
}

/// Copies the directory `from` to `to`.
fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("the directory is made");
    for entry in std::fs::read_dir(from)
        .expect("the directory reads")
        .flatten()
    {
        let (path, target) = (entry.path(), to.join(entry.file_name()));
        if path.is_dir() {
            copy(&path, &target);
        } else {
            std::fs::copy(&path, &target).expect("the file is copied");
        }
    }
}

/// Returns the file of the kernel's built guest `guest`.
fn guest_wasm(guest: &str) -> PathBuf {
    workspace()
        .join("kernel/guests/target/wasm32-wasip3/release")
        .join(format!("guest_{}.wasm", guest.replace('-', "_")))
}

/// Returns the world of the component in the file `wasm`: each interface it imports and exports
/// that holds a function, but `wasi:cli`, `wasi:clocks` and `wasi:random`, which the kernel
/// serves to every component.
///
/// # Panics
///
/// Panics where the file does not read or is no component.
fn world_of(wasm: &Path) -> World {
    use wit_parser::decoding::{DecodedWasm, decode};
    use wit_parser::{WorldItem, WorldKey};
    let bytes = std::fs::read(wasm)
        .unwrap_or_else(|error| panic!("`{}` is not built: {error}", wasm.display()));
    let DecodedWasm::Component(resolve, world) = decode(&bytes).expect("a component") else {
        panic!("`{}` is no component", wasm.display());
    };
    let served = ["wasi:cli/", "wasi:clocks/", "wasi:random/"];
    let world = &resolve.worlds[world];
    let named = |(key, item): (&WorldKey, &WorldItem)| match item {
        WorldItem::Interface { id, .. } if !resolve.interfaces[*id].functions.is_empty() => {
            let name = resolve.name_world_key(key);
            (!served.iter().any(|package| name.starts_with(package))).then_some(name)
        }
        _ => None,
    };
    World {
        imports: world.imports.iter().filter_map(named).collect(),
        exports: world.exports.iter().filter_map(named).collect(),
    }
}

/// How a command ended and what it wrote, without colour.
#[derive(Debug)]
pub struct Shown {
    /// How it ended: its exit, or its refusal.
    pub exit: Result<Exit, Refusal>,
    /// What it wrote, for a person to read.
    pub text: String,
}

/// A locket in one process.
pub struct Sim {
    seed: u64,
    root: Seed<Root>,
    locket: Name,
    hosts: Arc<Hosts>,
    /// The locket's directory, under the command's root.
    files: PathBuf,
    /// The root of the machine the command runs on.
    command: PathBuf,
    /// The machine the command runs on: the locket's Mac, or none of its hosts.
    operator_machine: Name,
    operator: Kernel,
    /// The newest declaration the simulation stated.
    declared: Mutex<Option<Declaration>>,
    /// The loopback ports of the edge.
    ports: Ports,
    vendors: Arc<Vendors>,
    directory: tempfile::TempDir,
}

impl fmt::Debug for Sim {
    /// Writes each host that runs and what its kernel runs, and its machine; and nix's builds.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "the simulation of seed {}", self.seed)?;
        for (host, kernel) in self.hosts.running() {
            writeln!(f, "{host}: {:?}", kernel.status())?;
            writeln!(f, "  machine: {:?}", self.hosts.machine(&host).state())?;
        }
        writeln!(f, "builds: {:?}", self.hosts.nix.builds())
    }
}

impl Drop for Sim {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "the simulation of seed {} failed; LOCKET_SEED={} replays it",
                self.seed, self.seed
            );
        }
    }
}

impl Sim {
    /// Starts the locket `locket` states with the whole release, as [`Builder::start`] does.
    pub async fn new(locket: &str) -> Sim {
        Sim::builder(locket).start().await
    }

    /// Returns the builder of the locket whose `locket.toml` is `locket`.
    pub fn builder(locket: &str) -> Builder {
        Builder {
            locket: locket.to_owned(),
            seed: None,
            release: None,
            evaluations: Vec::new(),
            apps: Vec::new(),
            written: Vec::new(),
            acme: First::Lasting,
            undeclared: false,
            iroh: false,
        }
    }

    /// Returns the seed every key and all randomness derive from.
    #[must_use]
    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// Returns the declaration the files state at serial 1 with the release, as a deploy states
    /// it.
    fn stated(&self) -> Declaration {
        let nix = &self.hosts.nix;
        let printed = nix.printed();
        let opened = locket_cli::Opened::read(&self.files, &printed.lockets, None)
            .expect("the files state a locket");
        let mut evaluated = Evaluated::hosts(&printed).expect("the hosts evaluate");
        for (name, source) in manifest::apps(&opened.locket).expect("the apps") {
            evaluated.apps.insert(name, nix.flake(&source));
        }
        let release = locket_cli::Release {
            components: self.hosts.release.clone(),
            flake: None,
        };
        let release = release.stated().expect("the release");
        let files = &opened.directory.files;
        let stated = manifest::Manifest::new(files, &opened.locket, &release, &evaluated);
        let (secrets, _) = stated.secrets().expect("the secrets");
        let credentials = (opened.locket.hosts.keys())
            .map(|host| {
                let names = Names {
                    locket: opened.locket.name.clone(),
                    host: host.clone(),
                };
                let credential = Credential::new(&self.root, names, opened.locket.relay.clone());
                (host.clone(), credential)
            })
            .collect();
        let sealed = opened
            .directory
            .sealed(&self.root, &opened.seed(&self.root), &secrets);
        let keys = Keys {
            credentials,
            sealed: sealed.expect("the sealed files"),
        };
        let declared = stated.declare(&keys);
        let mut declaration = declared.expect("the files state a declaration").declaration;
        declaration.serial = 1;
        self.copied(&declaration);
        declaration
    }

    /// Adds each derivation `declaration` states to the store of the builder that builds it, as a
    /// deploy copies them.
    fn copied(&self, declaration: &Declaration) {
        for builder in &declaration.builders {
            let derivations = declaration.builds(builder.as_str());
            let derivations: Vec<_> = derivations
                .map(|built| built.derivation.path.clone())
                .collect();
            self.hosts.nix.add(builder, derivations);
        }
    }

    /// Returns the newest declaration stated: at the start, by [`Sim::declare`], or by a deploy.
    ///
    /// # Panics
    ///
    /// Panics where none is.
    #[must_use]
    pub fn declaration(&self) -> Declaration {
        let held = self.hosts.running().into_values();
        let held = held.filter_map(|kernel| kernel.declaration());
        let held = held.max_by_key(|declaration| declaration.serial);
        let declared = lock(&self.declared).clone();
        match (held, declared) {
            (Some(held), Some(declared)) if declared.serial >= held.serial => declared,
            (Some(held), _) => (*held).clone(),
            (None, Some(declared)) => declared,
            (None, None) => panic!("no declaration is stated"),
        }
    }

    /// States the declaration `edit` makes of the newest at the next serial: copies each builder
    /// the derivations it builds, as a deploy does; signs it, publishes it on `locket:declaration`,
    /// and hands it to each running host.
    pub async fn declare(&self, edit: impl FnOnce(&mut Declaration)) {
        let mut declaration = self.declaration();
        edit(&mut declaration);
        declaration.serial += 1;
        self.copied(&declaration);
        *lock(&self.declared) = Some(declaration.clone());
        self.hand(self.sign(&declaration)).await;
    }

    /// Publishes `signed` on `locket:declaration` and hands it to each running host, which applies
    /// it where the locket's key signed it.
    pub async fn hand(&self, signed: Signed) {
        if let Ok(declaration) = schema::decode::<Declaration>(&signed.declaration) {
            for host in self.hosts.running().keys() {
                let root = self.root(host);
                let placed = declaration.components.values();
                let placed = placed.filter(|component| component.runs_on(host.as_str()));
                for path in placed.flat_map(|component| component.grants.filesystem.keys()) {
                    let path = root.join(path.trim_start_matches('/'));
                    std::fs::create_dir_all(path).expect("a granted directory");
                }
            }
        }
        for kernel in self.hosts.running().values().chain([&self.operator]) {
            drop(kernel.declare(signed.clone()));
        }
        let topic = self.operator.log().topic::<Signed>();
        self.read(async || topic.publish(&signed).await).await;
    }

    /// Returns `declaration` signed by the locket's key.
    #[must_use]
    pub fn sign(&self, declaration: &Declaration) -> Signed {
        Signed::sign(declaration, &self.root.child(&self.locket))
    }

    /// Returns `declaration` signed by a key the locket does not hold.
    #[must_use]
    pub fn forge(&self, declaration: &Declaration) -> Signed {
        let other = schema::test::root(!self.seed);
        Signed::sign(declaration, &other.child(&self.locket))
    }

    /// Writes `contents` as the file `path` of the locket's directory; a `.secret` is sealed
    /// under the key.
    ///
    /// # Panics
    ///
    /// Panics where the file is not written.
    pub fn write(&self, path: &str, contents: &str) {
        written(&self.root, &self.files, path, contents);
    }

    /// Returns the machine the command runs on, its kernels' state in `state`: the locket's Mac
    /// where it states one, its programs the stand-ins', its kernels on the simulation's network.
    #[must_use]
    fn command(&self, state: &str) -> locket_cli::Machine {
        command_machine(&self.hosts, &self.operator_machine, &self.command, state)
    }

    /// Runs `deploy` with `consent`, from the command's state directory.
    pub async fn deploy(&self, consent: Consent) -> Shown {
        self.deploy_from("state", consent).await
    }

    /// Runs `deploy` with `consent` from the state directory `state` of the command's machine,
    /// as a deploy from another checkout of the files, which knows nothing the command's own
    /// state holds.
    pub async fn deploy_from(&self, state: &str, consent: Consent) -> Shown {
        let within = locket_cli::Within::Named(self.files.clone());
        let mut out = Vec::new();
        let machine = self.command(state);
        let exit = locket_cli::deploy(&self.root, &within, None, machine, consent, &mut out).await;
        shown(exit, &out)
    }

    /// Runs `locket cost`, from the state directory `cost`.
    pub async fn cost(&self) -> Shown {
        let within = locket_cli::Within::Named(self.files.clone());
        let mut out = Vec::new();
        let machine = self.command("cost");
        let exit = locket_cli::cost(&self.root, &within, None, machine, &mut out).await;
        shown(exit, &out)
    }

    /// Runs `locket status`, from the state directory `status`.
    pub async fn status(&self) -> Shown {
        let within = locket_cli::Within::Named(self.files.clone());
        let machine = self.command("status");
        let mut out = Vec::new();
        let exit = async {
            let address = within.address(&machine, None).await?;
            let operator = locket_cli::Operator::new(&self.root, address, machine);
            let shown = locket_cli::Shown::default();
            locket_cli::status(&operator, shown, &mut out).await
        }
        .await;
        shown(exit, &out)
    }

    /// Stops the host's kernel, as its machine powered off; its directories stay.
    pub async fn stop(&self, host: &Name) {
        self.hosts.stop(host).await;
    }

    /// Starts the host's kernel from its directories, as at boot.
    pub async fn start(&self, host: &Name) {
        self.hosts.start(host).await;
    }

    /// Stops and starts the host's kernel.
    pub async fn reboot(&self, host: &Name) {
        self.hosts.reboot(host).await;
    }

    /// Stops the host, empties its directories and its store, and starts it again waiting for a
    /// declaration, as a machine made again.
    pub async fn lose(&self, host: &Name) {
        self.hosts.lose(host).await;
    }

    /// Returns the endpoint id of `host`, as the network names it.
    fn id(&self, host: &Name) -> EndpointId {
        EndpointId::from(self.root.child(&self.locket).child(host).id())
    }

    /// Partitions `a` from `b`.
    pub fn partition(&self, a: &Name, b: &Name) {
        self.hosts.network.partition(self.id(a), self.id(b));
    }

    /// Heals the partition of `a` and `b`.
    pub fn heal(&self, a: &Name, b: &Name) {
        self.hosts.network.heal(self.id(a), self.id(b));
    }

    /// Runs a schedule of faults over `hosts`, drawn from the seed, until [`Faults::end`].
    #[must_use]
    pub fn faults(&self, hosts: &[Name]) -> Faults {
        let applied: Arc<Mutex<Vec<Fault>>> = Arc::default();
        let ids: BTreeMap<Name, EndpointId> = hosts
            .iter()
            .map(|host| (host.clone(), self.id(host)))
            .collect();
        let schedule = schedule(
            Arc::clone(&self.hosts),
            ids.clone(),
            self.seed,
            Arc::clone(&applied),
        );
        Faults {
            hosts: Arc::clone(&self.hosts),
            ids,
            applied,
            _schedule: AbortOnDropHandle::new(tokio::spawn(schedule)),
        }
    }

    /// Returns the network in memory: its loss, its delay, and what it carried.
    #[must_use]
    pub fn network(&self) -> &net::Network {
        &self.hosts.network
    }

    /// Returns the kernel of the host.
    ///
    /// # Panics
    ///
    /// Panics where the host's kernel does not run.
    #[must_use]
    pub fn kernel(&self, host: &Name) -> Kernel {
        let kernel = self.hosts.kernel(host);
        kernel.unwrap_or_else(|| panic!("`{host}`'s kernel does not run"))
    }

    /// Returns the directory a path of the host is under: `/run/secrets` is
    /// `root(host).join("run/secrets")`.
    #[must_use]
    pub fn root(&self, host: &Name) -> PathBuf {
        self.hosts.directories(host).root
    }

    /// Sends `request` as the operator to `to` on the kernel of `on`, the operator's own where
    /// `None`.
    ///
    /// # Errors
    ///
    /// Returns the function's `error`, and the kernel's as [`Kernel::request`] does.
    pub async fn request<R: Request>(
        &self,
        to: &Name,
        on: Option<&Name>,
        request: impl Into<Message<R>>,
    ) -> schema::Result<Message<R::Response>> {
        let kernel = Name::from_static(native::KERNEL);
        self.operator.request(&kernel, on, to, request).await
    }

    /// Sends `request`, which carries no stream, as the operator to `placement`'s component on
    /// its host, and returns the value it answers.
    ///
    /// # Errors
    ///
    /// As [`Sim::request`].
    pub async fn call<R: Request>(
        &self,
        placement: &Placement,
        request: R,
    ) -> schema::Result<R::Response> {
        let to = (&placement.component, Some(&placement.host));
        let answer = self.request::<R>(to.0, to.1, request).await;
        answer.map(|message| message.value)
    }

    /// Returns the time of the simulation's wall clock, which every kernel reads: [`EPOCH`] when
    /// it started, and since then as tokio's clock.
    #[must_use]
    pub fn now(&self) -> Duration {
        wasmtime_wasi::HostWallClock::now(&self.hosts.clock)
    }

    /// Sends `request` as `sender`, from the kernel of its host, to `to` on the kernel of `on`,
    /// its own where `None`.
    ///
    /// # Errors
    ///
    /// As [`Sim::request`].
    ///
    /// # Panics
    ///
    /// Panics where the sender's host does not run.
    pub async fn request_as<R: Request>(
        &self,
        sender: &Placement,
        to: &Name,
        on: Option<&Name>,
        request: impl Into<Message<R>>,
    ) -> schema::Result<Message<R::Response>> {
        let kernel = self.kernel(&sender.host);
        kernel.request(&sender.component, on, to, request).await
    }

    /// Sends `request` to the edge's HTTPS port, for its authority's name, trusting the ACME
    /// directory's CA, once the edge presents a certificate of the name the CA issued; returns
    /// the response.
    ///
    /// # Panics
    ///
    /// Panics where the request names no host, the edge presents no such certificate within
    /// [`WAIT`], or it does not answer.
    pub async fn https(&self, request: http::Request<Bytes>) -> http::Response<Bytes> {
        let name = request
            .uri()
            .host()
            .expect("a request names its host")
            .to_owned();
        let trusted = Arc::new(Trusted::new(&self.vendors.acme.ca()));
        let tls = self.until(async || {
            let verifier = Arc::clone(&trusted);
            acme::tls(self.ports.https, &name, b"http/1.1", verifier)
                .await
                .ok()
        });
        let tls = tls.await;
        let request = request.map(Full::new);
        let (status, headers, body) = acme::exchange(tls, request).await.expect("an answer");
        let mut response = http::Response::new(body);
        *response.status_mut() = status;
        *response.headers_mut() = headers;
        response
    }

    /// Returns the loopback address of the edge's public port `port`: 443 and 80 at the
    /// simulation's own, any other at itself.
    #[must_use]
    pub fn address(&self, port: u16) -> SocketAddr {
        let port = match port {
            443 => self.ports.https,
            80 => self.ports.http,
            port => port,
        };
        SocketAddr::from((Ipv4Addr::LOCALHOST, port))
    }

    /// Hands the operator's kernel the newest declaration a host holds, where it keeps an older
    /// one, as the command hands its own the one the hosts keep.
    fn introduce(&self) {
        let held = self.hosts.running().into_values();
        let held = held.filter_map(|kernel| kernel.declaration());
        if let Some(newest) = held.max_by_key(|declaration| declaration.serial) {
            let kept = self.operator.declaration().map(|kept| kept.serial);
            if kept.is_none_or(|kept| kept < newest.serial) {
                drop(self.operator.declare(self.sign(&newest)));
            }
        }
    }

    /// Returns what `read` returns once it is `Ok`, read again while it fails transiently, the
    /// operator's kernel introduced first ([`Sim::introduce`]).
    ///
    /// # Panics
    ///
    /// Panics where it fails otherwise, or [`WAIT`] passes first.
    async fn read<T>(&self, mut read: impl AsyncFnMut() -> log::Result<T>) -> T {
        self.until(async || {
            self.introduce();
            match read().await {
                Ok(value) => Some(value),
                Err(error) if error.is_transient() => None,
                Err(error) => panic!("the log refuses the operator: {error}"),
            }
        })
        .await
    }

    /// Returns each event a subscription of the operator's to `topic` from `start` yields
    /// before its first bookmark: the topic as it stands.
    ///
    /// # Panics
    ///
    /// Panics where the log refuses the operator, or [`WAIT`] passes first.
    async fn stood(&self, topic: &TopicName, start: Start) -> Vec<Record> {
        self.introduce();
        let mut subscription = self.operator.log().subscription(topic, None, start);
        let mut events = Vec::new();
        let read = async {
            while let Some(item) = subscription.next().await {
                match item.expect("the log admits the operator") {
                    Item::Event(event) => events.push(event),
                    Item::Bookmark(_) => break,
                }
            }
        };
        let read = tokio::time::timeout(WAIT, read).await;
        assert!(read.is_ok(), "the log held no bookmark within {WAIT:?}\n{self:?}");
        events
    }

    /// Returns every event of `E`'s topic, in order, as the operator reads it.
    pub async fn events<E: Event>(&self) -> Vec<E> {
        let events = self.stood(&E::TOPIC, Start::All).await.into_iter();
        let events = events.filter_map(|event| event.decode::<E>().expect("an `E`").value);
        events.collect()
    }

    /// Returns the newest event of each key of `E`'s topic.
    pub async fn table<E>(&self) -> BTreeMap<E::Key, E>
    where
        E: Event,
        E::Key: std::str::FromStr + Ord,
    {
        let newest = self.stood(&E::TOPIC, Start::Newest).await.into_iter();
        let rows = newest.filter_map(|event| {
            let key = event.key.parse().ok()?;
            Some((key, event.decode::<E>().expect("an `E`").value?))
        });
        rows.collect()
    }

    /// Returns the newest event of `key`, where it holds a value.
    pub async fn newest<E>(&self, key: &E::Key) -> Option<E>
    where
        E: Event,
        E::Key: fmt::Display,
    {
        let topic = self.operator.log().topic::<E>();
        let record = self.read(async || topic.get(key).await).await;
        record.and_then(|record| record.value)
    }

    /// Returns what `holds` returns once it is `Some`, asking again each 100 ms of simulated time.
    ///
    /// # Panics
    ///
    /// Panics with the simulation's state where [`WAIT`] passes first.
    pub async fn until<T>(&self, mut holds: impl AsyncFnMut() -> Option<T>) -> T {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            if let Some(held) = holds().await {
                return held;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "nothing held within {WAIT:?}\n{self:?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Waits until each running host applies the newest declaration, runs each component it
    /// places, and has published that status on the log.
    pub async fn settled(&self) {
        self.until(async || {
            let serial = self.declaration().serial;
            let running = self.hosts.running();
            let published = self.table::<Status>().await;
            let settled = running.iter().all(|(host, kernel)| {
                let status = kernel.status();
                let runs = status.components.values();
                status.serial == Some(serial)
                    && runs.into_iter().all(|state| *state == State::Running)
                    && published.get(host) == Some(&status)
            });
            settled.then_some(())
        })
        .await;
    }

    /// Starts appending a line as the operator each 100 ms, recording each append acknowledged.
    #[must_use]
    pub fn ledger(&self) -> Ledger {
        self.introduce();
        let acknowledged: Arc<Mutex<Vec<u64>>> = Arc::default();
        let recorded = Arc::clone(&acknowledged);
        let topic = self.operator.log().topic::<Diagnostic>();
        let appending = tokio::spawn(async move {
            for count in 0..u64::MAX {
                let line = Diagnostic {
                    host: Name::from_static(LEDGER),
                    component: Name::from_static(LEDGER),
                    line: count.to_string(),
                };
                if topic.publish(&line).await.is_ok() {
                    lock(&recorded).push(count);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
        Ledger {
            acknowledged,
            _appending: AbortOnDropHandle::new(appending),
        }
    }

    /// Asserts that every line `ledger` appended and was acknowledged is in the log once, in
    /// order.
    ///
    /// # Panics
    ///
    /// Panics where one is not, or is twice, or out of order.
    pub async fn held(&self, ledger: Ledger) {
        let acknowledged = lock(&ledger.acknowledged).clone();
        drop(ledger);
        let lines = self.events::<Diagnostic>().await;
        let counts: Vec<u64> = lines
            .iter()
            .filter(|line| line.component.as_str() == LEDGER)
            .filter_map(|line| line.line.parse().ok())
            .filter(|count| acknowledged.contains(count))
            .collect();
        assert_eq!(
            counts, acknowledged,
            "every acknowledged line is held once, in order"
        );
    }

    /// Declares a new system for `host`, as a changed module states it, and returns its switch
    /// once that serial's switch has ended.
    ///
    /// # Panics
    ///
    /// Panics where the declaration states no host `host`.
    pub async fn switch(&self, host: &Name) -> Switch {
        let built = self.nix().change(host);
        self.declare(|declaration| {
            let stated = declaration
                .hosts
                .get_mut(host)
                .expect("the host is declared");
            stated.system = Some(built);
        })
        .await;
        self.switched(host, self.declaration().serial).await
    }

    /// Returns `host`'s switch of `serial` once it has ended.
    pub async fn switched(&self, host: &Name, serial: u64) -> Switch {
        self.until(async || {
            let switch = self.newest::<Switch>(host).await?;
            let ended = switch.serial == serial && switch.attempt().ended;
            ended.then_some(switch)
        })
        .await
    }

    /// Returns each stage `host`'s switch of `serial` was published at, in order.
    pub async fn stages(&self, host: &Name, serial: u64) -> Vec<Stage> {
        let switches = self.events::<Switch>().await.into_iter();
        let switches = switches.filter(|switch| switch.host == *host && switch.serial == serial);
        switches.map(|switch| switch.stage).collect()
    }

    /// Returns the build of `derivation` for `serial` once it has ended.
    pub async fn built(&self, derivation: &StorePath, serial: u64) -> Build {
        self.until(async || {
            let build = self.newest::<Build>(derivation).await?;
            let ended = build.serial == serial && build.attempt().ended;
            ended.then_some(build)
        })
        .await
    }

    /// Returns the kernel's guest `guest` (`kernel/guests/<guest>`) as a component on `hosts`:
    /// its source the build of the guest's file, its world what the file imports and exports, no
    /// hostname, setting or grant, and 64 MiB of memory. A test states the rest of it with
    /// `Component { grants, ..sim.guest(..) }`.
    ///
    /// # Panics
    ///
    /// Panics where the guest is not built (`kernel/guests/build`).
    #[must_use]
    pub fn guest(&self, guest: &str, hosts: &[Name]) -> Component {
        let wasm = guest_wasm(guest);
        let built = schema::test::built(guest, Platform::Aarch64Linux);
        self.nix().install(&built.path, wasm.clone(), &[]);
        Component {
            source: Source::Store(built),
            world: world_of(&wasm),
            hosts: hosts.to_vec(),
            hostnames: Vec::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 64 << 20,
        }
    }

    /// Adds the build `built`, whose WebAssembly's file holds `wasm`, to the store of each of
    /// `hosts`, as a host fetches an app it runs.
    pub fn install(&self, built: &Built, wasm: &[u8], hosts: &[Name]) {
        let file = self.directory().join("builds").join(built.path.hash_part());
        std::fs::create_dir_all(file.parent().expect("a file has a directory")).expect("made");
        std::fs::write(&file, wasm).expect("the build is written");
        self.nix().install(&built.path, file, hosts);
    }

    /// Declares `component` as `name`, each of its hosts holding its build, the native
    /// components' grants derived again as a deploy derives them ([`native::components`]: `object`
    /// reads each container a component is granted); returns its placement on its first host once
    /// that host applies the declaration and the component's instance there has run or ended: it
    /// is [`State::Running`], [`State::Restarting`], or [`State::Replacing`] by an instance that
    /// ended.
    ///
    /// # Panics
    ///
    /// Panics where `name` is no name, or `component` states no host.
    pub async fn place(&self, name: &str, component: Component) -> Placement {
        let name: Name = name.parse().expect("a component's name");
        let placement = Placement {
            component: name.clone(),
            host: component
                .hosts
                .first()
                .expect("a host to place it on")
                .clone(),
        };
        if let Some(built) = component.built() {
            for host in &component.hosts {
                self.nix().add(host, [built.path.clone()]);
            }
        }
        self.declare(|declaration| {
            declaration.components.insert(name, component);
            let components = declaration.components.values();
            let containers: BTreeSet<TopicName> = components
                .flat_map(|component| component.grants.containers.keys().cloned())
                .collect();
            for (native, _, grants) in native::components(&containers) {
                if let Some(stated) = declaration.components.get_mut(&native) {
                    stated.grants = grants;
                }
            }
        })
        .await;
        let serial = Some(self.declaration().serial);
        self.until(async || {
            let status = self.hosts.kernel(&placement.host)?.status();
            let state = status.components.get(&placement.component)?;
            let ended = matches!(
                state,
                State::Running | State::Restarting(_) | State::Replacing(Some(_))
            );
            (status.serial == serial && ended).then_some(())
        })
        .await;
        placement
    }

    /// Returns the state of `placement` in its host's status once `holds` is true of it.
    pub async fn state(&self, placement: &Placement, holds: impl Fn(&State) -> bool) -> State {
        self.until(async || {
            let status = self.hosts.kernel(&placement.host)?.status();
            let state = status.components.get(&placement.component)?;
            holds(state).then(|| state.clone())
        })
        .await
    }

    /// Returns each record of `topic`, in order, with its offset, key, author and time, as the
    /// operator reads them.
    pub async fn records(&self, topic: &TopicName) -> Vec<Record> {
        self.stood(topic, Start::All).await
    }

    /// Publishes `signed` on `locket:declaration` and hands it to no host.
    pub async fn publish(&self, signed: Signed) {
        let topic = self.operator.log().topic::<Signed>();
        self.read(async || topic.publish(&signed).await).await;
    }

    /// Returns the log as `principal` reaches it from the kernel of its host: the operator's for
    /// the operator and for nobody.
    ///
    /// # Panics
    ///
    /// Panics where the host of a component's principal does not run.
    #[must_use]
    pub fn log_as(&self, principal: &Principal) -> log::Log {
        match principal.placement() {
            Some(placement) => self.kernel(&placement.host).log().by(principal.clone()),
            None => self.operator.log().by(principal.clone()),
        }
    }

    /// Starts the kernel of a machine of the locket's key whose host the declaration does not
    /// list, handed the newest declaration, and returns it: a stranger, whose endpoint no member
    /// knows. It sends a request as any sender, hands a declaration
    /// ([`Kernel::request`] of [`schema::kernel::Declare`]), and opens the log's protocol
    /// ([`Kernel::log`]); each host it reaches names it [`Principal::Anonymous`].
    ///
    /// # Panics
    ///
    /// Panics where no declaration is stated, or the kernel does not start.
    pub async fn stranger(&self) -> Kernel {
        let host = Name::from_static(STRANGER);
        let names = Names {
            locket: self.locket.clone(),
            host: host.clone(),
        };
        let credential = Credential::new(&self.root, names, None);
        let seed = credential.seed();
        let endpoint = self
            .hosts
            .endpoint(seed.endpoint_key(), EndpointId::from(seed.id()))
            .await;
        let directory = self.directory().join("strangers").join(host.as_str());
        let directories = Directories {
            root: directory.join("root"),
            state: directory.join("state"),
        };
        let kernel = Kernel::host(credential, endpoint, directories)
            .clock(self.hosts.clock)
            .seed(self.seed)
            .start()
            .await
            .expect("the stranger's kernel starts");
        kernel
            .declare(self.sign(&self.declaration()))
            .expect("the stranger holds the declaration");
        kernel
    }

    /// Returns whether the object store of `host` holds the content of `hash`, by the store's own
    /// key of it.
    pub async fn stored(&self, host: &Name, hash: &Hash) -> bool {
        let store = self.hosts.store(host);
        store.head(&content(hash)).await.is_ok()
    }

    /// Replaces the content of `hash` in the object store of `host` with `bytes`, as a disk that
    /// fails.
    ///
    /// # Panics
    ///
    /// Panics where the store does not hold the content.
    pub async fn corrupt(&self, host: &Name, hash: &Hash, bytes: &[u8]) {
        assert!(
            self.stored(host, hash).await,
            "`{host}` holds no content of `{hash}`"
        );
        let store = self.hosts.store(host);
        let put = store.put(&content(hash), bytes.to_vec().into()).await;
        put.expect("the content is written");
    }

    /// Returns each symbolic link under `path` of `host`'s root, by its path below `path`, with
    /// its target.
    #[must_use]
    pub fn links(&self, host: &Name, path: &str) -> BTreeMap<PathBuf, PathBuf> {
        let top = self.root(host).join(path.trim_start_matches('/'));
        let mut links = BTreeMap::new();
        let mut directories = vec![top.clone()];
        while let Some(directory) = directories.pop() {
            let Ok(entries) = std::fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if let Ok(target) = std::fs::read_link(&path) {
                    let below = path.strip_prefix(&top).expect("under the path").to_owned();
                    links.insert(below, target);
                } else if path.is_dir() {
                    directories.push(path);
                }
            }
        }
        links
    }

    /// Returns each file under `path` of `host`'s root, by its path below `path`, with its bytes.
    #[must_use]
    pub fn files(&self, host: &Name, path: &str) -> BTreeMap<PathBuf, Vec<u8>> {
        let top = self.root(host).join(path.trim_start_matches('/'));
        let mut files = BTreeMap::new();
        let mut directories = vec![top.clone()];
        while let Some(directory) = directories.pop() {
            let Ok(entries) = std::fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    directories.push(path);
                } else if let Ok(bytes) = std::fs::read(&path) {
                    let below = path.strip_prefix(&top).expect("under the path").to_owned();
                    files.insert(below, bytes);
                }
            }
        }
        files
    }

    /// Accepts the next connection on `port` of loopback, as a module's service on its host
    /// does, and returns it as it arrived: the PROXY header first, where the edge wrote one.
    ///
    /// # Panics
    ///
    /// Panics where the port does not bind, or no connection arrives within [`WAIT`].
    pub async fn backend(&self, port: u16) -> tokio::net::TcpStream {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await;
        let listener = listener.expect("the service's port binds");
        let accepted = tokio::time::timeout(WAIT, listener.accept()).await;
        let (stream, _) = accepted
            .expect("a connection arrives")
            .expect("it is accepted");
        stream
    }

    /// Returns nix, as every host and the command run it.
    #[must_use]
    pub fn nix(&self) -> &Nix {
        &self.hosts.nix
    }

    /// Returns the host's machine.
    #[must_use]
    pub fn machine(&self, host: &Name) -> Machine {
        self.hosts.machine(host)
    }

    /// Returns the Cloudflare account its stand-in holds.
    pub fn cloudflare(&self) -> MutexGuard<'_, Cloudflare> {
        lock(&self.vendors.cloudflare)
    }

    /// Returns the Google Cloud project its stand-in holds.
    pub fn google(&self) -> MutexGuard<'_, Google> {
        lock(&self.vendors.google)
    }

    /// Returns the GitHub owner its stand-in holds.
    pub fn github(&self) -> MutexGuard<'_, Github> {
        lock(&self.vendors.github)
    }

    /// Returns the ACME directory's stand-in.
    #[must_use]
    pub fn acme(&self) -> &Directory {
        &self.vendors.acme
    }

    /// Returns the directory of the simulation's files: each host's under `hosts/<host>`, the
    /// command's root under `command`.
    #[must_use]
    pub fn directory(&self) -> &Path {
        self.directory.path()
    }
}

/// Returns the key of the content of `hash` in a host's object store.
fn content(hash: &Hash) -> object_store::path::Path {
    object_store::path::Path::from(schema::object::key(hash))
}

/// Returns how a command that ended `exit`, writing `out`, ended, and what it wrote without
/// colour.
///
/// # Panics
///
/// Panics where it failed other than with a [`Refusal`].
fn shown(exit: anyhow::Result<Exit>, out: &[u8]) -> Shown {
    let text = anstream::adapter::strip_str(&String::from_utf8_lossy(out)).to_string();
    let exit = exit.map_err(|error| match error.downcast::<Refusal>() {
        Ok(refusal) => refusal,
        Err(error) => panic!("the command failed: {error:#}\n{text}"),
    });
    Shown { exit, text }
}

/// Appends as the operator while a scenario runs, recording each append acknowledged.
pub struct Ledger {
    acknowledged: Arc<Mutex<Vec<u64>>>,
    _appending: AbortOnDropHandle<()>,
}

impl fmt::Debug for Ledger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ledger")
            .field("acknowledged", &lock(&self.acknowledged).len())
            .finish_non_exhaustive()
    }
}

/// What a schedule of faults did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// Two hosts were partitioned from each other.
    Partition(Name, Name),
    /// Two hosts' partition healed.
    Heal(Name, Name),
    /// A host stopped.
    Stop(Name),
    /// A host started again.
    Start(Name),
}

/// A schedule of faults over some of a simulation's hosts, drawn from its seed, running until
/// [`Faults::end`]: every 200 ms to 2 s, one of a partition of two hosts, the heal of one, the
/// stop of a host while none is stopped, or its start.
pub struct Faults {
    hosts: Arc<Hosts>,
    ids: BTreeMap<Name, EndpointId>,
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
            ids,
            applied,
            _schedule,
        } = self;
        drop(_schedule);
        for a in ids.values() {
            for b in ids.values() {
                hosts.network.heal(*a, *b);
            }
        }
        for host in ids.keys() {
            hosts.join(host).await;
        }
        lock(&applied).clone()
    }
}

/// Runs the schedule of faults over the hosts of `ids`, drawn from `seed`, recording each in
/// `applied`.
async fn schedule(
    hosts: Arc<Hosts>,
    ids: BTreeMap<Name, EndpointId>,
    seed: u64,
    applied: Arc<Mutex<Vec<Fault>>>,
) {
    let mut random = StdRng::seed_from_u64(seed ^ 0x6661_756c_7473);
    let names: Vec<Name> = ids.keys().cloned().collect();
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
                hosts.network.partition(ids[&a], ids[&b]);
                partitioned.push((a.clone(), b.clone()));
                Fault::Partition(a, b)
            }
            1 if !partitioned.is_empty() => {
                let (a, b) = partitioned.remove(random.random_range(0..partitioned.len()));
                hosts.network.heal(ids[&a], ids[&b]);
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
