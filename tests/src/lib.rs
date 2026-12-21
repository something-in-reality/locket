//! A locket in one process. [`Sim`] runs the hosts' kernels on an in-memory network, driven by one
//! seed on tokio's paused clock, with stand-ins for the systems outside the locket.
//!
//! A test gives its locket as nix evaluates `locket.nix` (the canonical one is [`locket`], with
//! its other files in `tests/locket/`), and a flake for each app, built as a kernel guest
//! ([`Builder::app`]). The simulation starts the hosts a person installs and deploys the locket
//! with `locket deploy --yes`, as a person does ([`Sim::new`]); alternatively, the hosts wait for
//! a deploy that the test runs ([`Builder::undeclared`], [`Sim::deploy`]). A change is an edited
//! locket ([`Sim::configure`]) or a written file ([`Sim::write`]), followed by a deploy. The
//! command runs as a person runs it, at a terminal the test types into ([`Sim::type_line`]). Every
//! system outside the locket is a typed stand-in that is always present: [`Nix`], each host's
//! [`Machine`], the vendors' APIs ([`vendors`]) and the ACME directory ([`acme`]). A test changes
//! a stand-in's state and inspects what was done; it does not install any program.
//!
//! A test sends requests as a principal ([`Sim::operator`], [`Sim::component`],
//! [`Sim::stranger`]), acts on a host as its machine ([`Sim::host`]), and reads the database
//! ([`Sim::records`], [`Sim::table`], [`Sim::ended`]).
//!
//! A workload ([`Workload`]) draws from the seed the changes a person makes to the canonical
//! locket, for a test to deploy one by one under the schedule of faults ([`Faults`]).
//!
//! Every key, the faults, the vendors and each component's randomness are derived from the seed;
//! the clock is tokio's paused clock. A test runs in [`each_seed`], once for each seed in
//! `LOCKET_SEEDS`, on a runtime whose randomness is drawn from the seed. A wait is [`Sim::until`],
//! with a deadline of [`WAIT`] in simulated time. Once a test's body returns, each simulation it
//! started is checked for the rules every simulation keeps ([`Invariant`]).
//!
//! The kernels' `wasi:sockets` reach a network in memory, on which each host has its addresses
//! and its own loopback, and the internet's services answer at [`SERVICES`] over TLS from the
//! ACME directory's CA. A test connects to a host as a client on the internet ([`Sim::connect`],
//! [`Sim::tcp`]) and listens on a host's loopback as its service ([`Sim::backend`]).

pub mod acme;
mod bodies;
mod clock;
mod faults;
mod fixture;
pub mod guests;
mod history;
mod hosts;
mod internet;
mod invariants;
pub mod machine;
mod nix;
mod programs;
mod sockets;
mod terminal;
pub mod vendors;
mod workload;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use database::Database;
use futures::{FutureExt as _, StreamExt as _};
use http_body_util::Full;
use identity::{Credential, EndpointId, Names, RelayUrl, Root, Seed};
use kernel::{Directories, Kernel, Message};
use manifest::{Evaluation, Locket, SecretFile};
use object_store::memory::InMemory;
use parking_lot::{Mutex, MutexGuard};
use rustls::pki_types::{CertificateDer, ServerName};
use schema::certificate::Certificate;
use schema::database::{Database as _, Offset, Put, Record, Start, Subscription, Topic};
use schema::declaration::{Declaration, Envelope, Platform, Signed};
use schema::kernel::{Declare, Diagnostic, State, Status};
use schema::nix::{Attempt, Build, Switch};
use schema::{Event, Name, Placement, Principal, Site, TopicName};
use schema::{Request, native};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio_rustls::TlsConnector;
use tokio_util::task::AbortOnDropHandle;

pub use cli::{Exit, KeyAction, Refusal, Verb};
pub use expect_test::expect;
pub use faults::{Acknowledged, Fault, Faults, Ledger, Reached};
pub use fixture::{
    HOSTS, PLAIN, PROBE, RUNS, VM, deploy, granted, guested, hand, installed, kernel, placed,
    probed, switch, with_apps,
};
pub use history::History;
pub use hosts::Host;
pub use internet::{CLIENT, Dns, SERVICES};
pub use invariants::Invariant;
pub use machine::{FAILURE, Machine, Op};
pub use nix::Nix;
pub use workload::{Change, Workload};

use crate::acme::{Directory, First, Trusted};
use crate::clock::Paused;
use crate::faults::{Appender, Counts};
use crate::hosts::{Hosts, Parts};
use crate::internet::{CLIENTS, Internet, Net, Vendors};
use crate::programs::Programs;
use crate::terminal::Terminal;
use crate::vendors::{Cloudflare, Failures, Github, Google};

/// The canonical locket, and the parts a test builds a locket of.
pub use manifest::test::{app, guest, host, locket, machine};

/// The simulated time a wait lasts before it fails. It is thirty minutes, so a wait outlasts a
/// deploy, which ends unfinished once no host has changed for twenty minutes.
pub const WAIT: Duration = Duration::from_secs(30 * 60);

/// The simulated time within which the check of a simulation's invariants reads each topic it
/// reads before it checks only what it does not read.
const READ: Duration = Duration::from_secs(5 * 60);

/// The most a host's wall clock is ahead of the simulation's, or behind it, in a skewed
/// simulation ([`Builder::skewed`]): five minutes.
pub const SKEW: Duration = Duration::from_secs(5 * 60);

/// The environment variable that, while set, skews every simulation's clocks
/// ([`Builder::skewed`]).
const SKEWED: &str = "LOCKET_SKEW";

/// The time a simulation's clocks begin at: 2026-01-01T00:00:00Z.
pub const EPOCH: Duration = Duration::from_secs(1_767_225_600);

/// The canonical app's flake, which `flake.lock` locks as the input `site`. It builds the kernel
/// guest `web`.
const SITE: &str = "github:example/site";

/// The key file, in the root of the machine the command runs on.
const KEY: &str = "key";

/// The user the command runs as.
const USER: &str = "operator";

/// The name of the machine the command runs on if the locket declares no Mac.
const OPERATOR: &str = "operator";

/// The state directory on the command's machine where a run's kernels keep their state.
const STATE: &str = "state";

/// The state directory on the command's machine that `locket seal` runs in.
const SEAL: &str = "seal";

/// The host name of a stranger's machine. The stranger has the locket's key, but no declaration
/// lists the host.
const STRANGER: &str = "stranger";

/// Returns the seeds a test runs for: those in `LOCKET_SEEDS`, comma-separated, or 1, 2 and 3.
/// If `UPDATE_EXPECT` is set, returns only the first, so a snapshot is rewritten once.
///
/// # Panics
///
/// Panics if a seed is not a number.
fn seeds() -> Vec<u64> {
    let seeds: Vec<u64> = std::env::var("LOCKET_SEEDS").map_or_else(
        |_| vec![1, 2, 3],
        |seeds| {
            let seeds = seeds.split(',').map(|seed| seed.trim().parse());
            seeds.collect::<Result<_, _>>().expect("a seed is a number")
        },
    );
    let updating = std::env::var_os("UPDATE_EXPECT").is_some();
    let count = if updating { 1 } else { seeds.len() };
    seeds.into_iter().take(count).collect()
}

thread_local! {
    /// The seed of the run that [`each_seed`] is running on this thread. [`Builder::start`]
    /// derives from it.
    static SEED: Cell<Option<u64>> = const { Cell::new(None) };

    /// The simulations started by the run that [`each_seed`] is running on this thread, which it
    /// checks once the test's body returns; `None` outside such a run.
    static STARTED: RefCell<Option<Vec<Sim>>> = const { RefCell::new(None) };
}

/// The simulations a run of [`each_seed`] starts, from its start until it is dropped, however the
/// run ends.
struct Started;

impl Started {
    /// Begins collecting the simulations the run starts.
    fn begin() -> Started {
        STARTED.set(Some(Vec::new()));
        Started
    }

    /// Returns the simulations the run started, in order.
    fn take(&self) -> Vec<Sim> {
        STARTED.with_borrow_mut(|started| started.as_mut().map(std::mem::take).unwrap_or_default())
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        drop(STARTED.take());
    }
}

/// Runs `test` once for each seed in `LOCKET_SEEDS` (comma-separated; 1, 2 and 3 if unset), each
/// on its own runtime. The runtime has one thread and a paused clock, and draws its randomness
/// from the seed, including the order in which it wakes a channel's receivers and the branch
/// `select!` polls first. Each simulation the run starts derives every key and all randomness from
/// the seed, so a run is a function of the seed. A run that panics prints its seed, which
/// `LOCKET_SEEDS=<seed>` replays alone, and fails the test.
///
/// Once `test` returns, each simulation it started is checked for each [`Invariant`] it does not
/// break on purpose ([`Sim::breaks`]).
///
/// If `UPDATE_EXPECT` is set, `test` runs only for the first seed, so an `expect!` snapshot is
/// rewritten once, by one run.
///
/// ```no_run
/// #[test]
/// fn a_rule_as_a_clause() {
///     tests::each_seed(async || {
///         let sim = tests::Sim::new(tests::locket()).await;
///         sim.settled().await;
///     });
/// }
/// ```
///
/// # Panics
///
/// Panics if a run of `test` panics, if a simulation it started breaks an invariant, or if
/// `LOCKET_SEEDS` contains a seed that is not a number.
pub fn each_seed(test: impl AsyncFn()) {
    for seed in seeds() {
        SEED.set(Some(seed));
        let checked = async {
            let started = Started::begin();
            test().await;
            for sim in started.take() {
                sim.check().await;
            }
        };
        let ran = std::panic::catch_unwind(AssertUnwindSafe(|| run(seed, checked)));
        SEED.set(None);
        if let Err(panic) = ran {
            eprintln!("seed {seed} failed; LOCKET_SEEDS={seed} replays it");
            std::panic::resume_unwind(panic);
        }
    }
}

/// Runs `test` once, for the first seed of `LOCKET_SEEDS`, in real time, on a runtime of several
/// threads: the one exception to [`each_seed`], for a test of iroh on loopback, whose handshakes
/// wait on real sockets that a paused clock would race. Its keys are derived from the seed; its
/// timing is not.
///
/// # Panics
///
/// Panics if `test` panics, or if `LOCKET_SEEDS` contains a seed that is not a number.
pub fn in_real_time(test: impl AsyncFn()) {
    let seed = *seeds().first().expect("a seed");
    SEED.set(Some(seed));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("the runtime is built");
    let ran = std::panic::catch_unwind(AssertUnwindSafe(|| runtime.block_on(test())));
    SEED.set(None);
    if let Err(panic) = ran {
        eprintln!("seed {seed} failed; LOCKET_SEEDS={seed} replays it");
        std::panic::resume_unwind(panic);
    }
}

/// Runs `run` to completion on the [`each_seed`] runtime for `seed`.
///
/// # Panics
///
/// Panics if the runtime cannot be built.
fn run<T>(seed: u64, run: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .rng_seed(tokio::runtime::RngSeed::from_bytes(&seed.to_le_bytes()))
        .build()
        .expect("the runtime is built")
        .block_on(run)
}

/// Returns the directory of the workspace.
fn workspace() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// An edit to nix's evaluation of a host.
type Edit = Box<dyn FnOnce(&mut Evaluation) + Send>;

/// An app's flake as a test declares it: its reference, the guest it builds, and the text of its
/// `component.toml`, if it has one.
#[derive(Debug, Clone)]
struct App {
    source: String,
    guest: String,
    component: Option<String>,
}

/// Builds a [`Sim`].
#[must_use]
pub struct Builder {
    locket: Locket,
    evaluations: Vec<(Name, Edit)>,
    written: Vec<(String, String)>,
    apps: Vec<App>,
    locks: Vec<(String, String)>,
    acme: First,
    undeclared: bool,
    iroh: bool,
    skewed: bool,
}

impl fmt::Debug for Builder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Builder")
            .field("apps", &self.apps)
            .field("acme", &self.acme)
            .field("undeclared", &self.undeclared)
            .field("iroh", &self.iroh)
            .field("skewed", &self.skewed)
            .finish_non_exhaustive()
    }
}

impl Builder {
    /// Edits nix's evaluation of `host`, such as its hostnames, secrets, buckets, firewall or
    /// system.
    pub fn evaluate(
        mut self,
        host: &Name,
        edit: impl FnOnce(&mut Evaluation) + Send + 'static,
    ) -> Builder {
        self.evaluations.push((host.clone(), Box::new(edit)));
        self
    }

    /// Writes `contents` to the file `path` in the locket's directory before anything starts, as
    /// [`Sim::write`] does, such as a sealed file the first deploy reads.
    pub fn write(mut self, path: &str, contents: &str) -> Builder {
        self.written.push((path.to_owned(), contents.to_owned()));
        self
    }

    /// Declares the app flake `source`, of the form `github:<owner>/<repo>`, which `flake.lock`
    /// locks as the input `<repo>`. The flake builds the kernel guest `guest`, its `world.wit` is
    /// the guest's, and its `component.toml` contains the text `component`.
    ///
    /// A guest is one of `tests/guests`: `probe`, which tries each import governed by a grant;
    /// `prover`, which streams; `verifier`, whose world imports `prover`; `run`, a `wasi:cli/run`
    /// of `/state`; `web`, a `wasi:http/handler`; or `broken`, bytes in `prover`'s world that are
    /// not a component. The
    /// build's store path is named after the reference's last segment, so two flakes of the same
    /// guest are two separate builds.
    pub fn app(mut self, source: &str, guest: &str, component: &str) -> Builder {
        self.apps.push(App {
            source: source.to_owned(),
            guest: guest.to_owned(),
            component: Some(component.to_owned()),
        });
        self
    }

    /// Places the app `probe` on `host`, of the flake [`PROBE`], whose `component.toml` is
    /// `component`.
    pub fn probe(mut self, host: &Name, component: &str) -> Builder {
        let probe = Name::from_static("probe");
        self.locket.apps.insert(probe, app([host.clone()], []));
        self.app(PROBE, "probe", component)
    }

    /// Locks the input `input` to the flake `source` in `flake.lock`, after the inputs of each
    /// flake declared by [`Builder::app`].
    pub fn lock(mut self, input: &str, source: &str) -> Builder {
        self.locks.push((input.to_owned(), source.to_owned()));
        self
    }

    /// Issues the first certificate for each name with the validity given by `first`;
    /// [`First::Lasting`] if unset.
    pub fn acme(self, first: First) -> Builder {
        Builder {
            acme: first,
            ..self
        }
    }

    /// Leaves the hosts waiting for a declaration, which the test's first deploy provides.
    pub fn undeclared(self) -> Builder {
        Builder {
            undeclared: true,
            ..self
        }
    }

    /// Connects the kernels with iroh on loopback instead of the in-memory network. A test that
    /// uses it runs in real time ([`in_real_time`]).
    pub fn iroh(self) -> Builder {
        Builder { iroh: true, ..self }
    }

    /// Skews each host's wall clock from the simulation's by an offset drawn from the seed and
    /// the host's name, within five minutes either way. The operator's and the vendors' clocks
    /// are the simulation's. Every simulation is skewed while `LOCKET_SKEW` is set.
    pub fn skewed(self) -> Builder {
        Builder {
            skewed: true,
            ..self
        }
    }

    /// Starts each host a person installs, each machine running its image's system, and, unless
    /// undeclared, deploys the locket as [`Sim::deploy`] does. Each host that declares a
    /// `machine` starts once its vendor creates it, and each guest once its Mac creates it.
    ///
    /// # Panics
    ///
    /// Panics if the release or a guest is not built (the `wasm` step of `nix/gate`), the files
    /// declare no locket, a kernel does not start, or the deploy does not converge.
    pub async fn start(self) -> Sim {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let seed = SEED
            .get()
            .expect("a simulation starts in `each_seed` or `in_real_time`");
        let root = directory.path().join("command");
        let files = root.join("locket");
        std::fs::create_dir_all(&root).expect("the command's root");
        schema::test::root(seed)
            .write_new(root.join(KEY))
            .expect("the key is written");
        copy(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("locket"),
            &files,
        );
        let release = directory.path().join("release");
        let nix = Nix::new(files.clone(), self.locket.clone());
        let site = App {
            source: SITE.to_owned(),
            guest: "web".to_owned(),
            component: None,
        };
        flake(directory.path(), &nix, &site);
        nix::lock(&files, "site", SITE);
        for app in &self.apps {
            flake(directory.path(), &nix, app);
            let input = app.source.rsplit('/').next().unwrap_or(&app.source);
            nix::lock(&files, input, &app.source);
        }
        for (input, source) in &self.locks {
            nix::lock(&files, input, source);
        }
        for (host, edit) in self.evaluations {
            nix.evaluate(&host, edit);
        }
        let configured = self.locket;
        let locket = configured.name.clone();
        let mac =
            (configured.hosts.iter()).find(|(_, host)| host.platform == Platform::Aarch64Darwin);
        let machine = mac.map_or(Name::from_static(OPERATOR), |(name, _)| name.clone());
        let created: BTreeSet<Name> = (configured.hosts.iter())
            .filter(|(_, host)| host.machine.is_some() || host.guest.is_some())
            .map(|(name, _)| name.clone())
            .collect();
        let every: Vec<Name> = configured.hosts.keys().cloned().collect();
        let vendors = Arc::new(Vendors {
            dns: Mutex::default(),
            cloudflare: Mutex::new(Cloudflare {
                failures: Failures::new(seed, "cloudflare"),
                ..Cloudflare::default()
            }),
            google: Mutex::new(Google {
                failures: Failures::new(seed, "google"),
                ..Google::default()
            }),
            github: Mutex::new(Github {
                failures: Failures::new(seed, "github"),
                ..Github::default()
            }),
            acme: Arc::new(Directory::new(self.acme, seed)),
        });
        let net = Arc::new(Net::default());
        net.place(CLIENTS, BTreeSet::from([CLIENT]));
        net.place(OPERATOR, BTreeSet::from([internet::OPERATOR]));
        let loopback = self.iroh.then(net::Loopback::default);
        let hosts = Hosts::new(Parts {
            directory: directory.path().to_owned(),
            root: schema::test::root(seed),
            locket: locket.clone(),
            network: net::Network::new(seed),
            loopback,
            release: release.clone(),
            seed,
            clock: Paused::new(EPOCH),
            skewed: self.skewed || std::env::var_os(SKEWED).is_some(),
            nix: nix.clone(),
            vendors: Arc::clone(&vendors),
            net: Arc::clone(&net),
        });
        let edges: Vec<Name> = (configured.hosts.iter())
            .filter(|(_, host)| host.roles.contains(&manifest::Role::Edge))
            .map(|(name, _)| name.clone())
            .collect();
        let validated = Arc::downgrade(&hosts);
        vendors.acme.validate_with(Arc::new(move || {
            let Some(hosts) = validated.upgrade() else {
                return Vec::new();
            };
            let addresses = edges.iter().flat_map(|edge| hosts.addresses(edge));
            addresses
                .map(|address| SocketAddr::new(address, 443))
                .collect()
        }));
        let internet = Internet {
            vendors: Arc::clone(&vendors),
            hosts: Arc::downgrade(&hosts),
            net,
        };
        let serving = internet.serve();
        nix.root(&machine, root.clone());
        let command = Command {
            hosts: Arc::clone(&hosts),
            machine,
            root,
            files,
            typed: Arc::default(),
        };
        for (path, contents) in &self.written {
            command.write(path, contents).await;
        }
        let tokens = vendors::tokens(&configured);
        for (vendor, token) in &tokens {
            command
                .write(&format!("accounts/{vendor}/token.secret"), token)
                .await;
        }
        released(&release, &vendors.acme.ca_pem());
        let (operator, database) = command
            .kernel(&locket, configured.relay_url(), &tokens)
            .await;
        let sim = Sim {
            seed,
            root: schema::test::root(seed),
            locket,
            hosts,
            command,
            operator,
            database,
            vendors,
            counts: Arc::default(),
            broken: Arc::default(),
            _internet: Arc::new(serving),
            directory: Arc::new(directory),
        };
        STARTED.with_borrow_mut(|started| {
            if let Some(started) = started {
                started.push(sim.shared());
            }
        });
        for host in every.iter().filter(|host| !created.contains(*host)) {
            sim.hosts.start(host).await;
        }
        if !self.undeclared {
            sim.deploy().await;
        }
        sim
    }
}

/// Returns the world of the guest `guest`, its `wit/world.wit`, for `broken` the world of
/// `prover`.
///
/// # Panics
///
/// Panics if the guest's `world.wit` cannot be read.
fn world(guest: &str) -> String {
    let guest = if guest == "broken" { "prover" } else { guest };
    let path = guests().join(guest).join("wit/world.wit");
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("`{}` does not read: {error}", path.display()))
}

/// Returns the directory of the tests' guests, whose `wit` holds the packages of their own that
/// their worlds use beside locket's.
fn guests() -> PathBuf {
    workspace().join("tests/guests")
}

/// Declares the flake of `app` to `nix`. Its source is a directory under `directory` that
/// contains the guest's world, the tests' own packages as `deps/`, and the app's
/// `component.toml`. Its build is the guest's WebAssembly, or, for `broken`, a file of bytes that
/// are not a component.
///
/// # Panics
///
/// Panics if a file cannot be written.
fn flake(directory: &Path, nix: &Nix, app: &App) {
    let name = app.source.replace([':', '/'], "-");
    let source = directory.join("sources").join(&name);
    std::fs::create_dir_all(&source).expect("the app's source");
    std::fs::write(source.join("world.wit"), world(&app.guest)).expect("the app's world");
    nix::symlink(&guests().join("wit"), &source.join("deps")).expect("the app's packages");
    if let Some(component) = &app.component {
        std::fs::write(source.join(manifest::Component::FILE), component)
            .expect("the app's component.toml");
    }
    let wasm = match app.guest.as_str() {
        "broken" => {
            let builds = directory.join("builds");
            std::fs::create_dir_all(&builds).expect("the builds' directory");
            let wasm = builds.join(format!("{name}.wasm"));
            std::fs::write(&wasm, b"no component").expect("the build is written");
            wasm
        }
        guest => guest_wasm(guest),
    };
    nix.app(&app.source, source, wasm);
}

/// The command as a person runs it, on the simulation's machine `machine`. Its root `root` is the
/// working directory and contains the key and the locket's files `files`. Each line typed at the
/// terminal is read once, by the first run that asks for it.
#[derive(Clone)]
struct Command {
    hosts: Arc<Hosts>,
    machine: Name,
    root: PathBuf,
    files: PathBuf,
    typed: Arc<Mutex<VecDeque<String>>>,
}

impl Command {
    /// Returns how the operator's kernel is created on the command's machine: on the simulation's
    /// network, with the stand-ins' programs, and on the simulation's clock, seed and internet.
    fn kernels(&self) -> cli::Kernels {
        let (hosts, machine, root) = (
            Arc::clone(&self.hosts),
            self.machine.clone(),
            self.root.clone(),
        );
        Arc::new(move |name, seed, relay, components, directories| {
            let hosts = Arc::clone(&hosts);
            let programs = Programs {
                machine: machine.clone(),
                root: root.clone(),
                hosts: Arc::downgrade(&hosts),
            };
            async move {
                let endpoint = hosts
                    .endpoint(
                        seed.endpoint_key(),
                        EndpointId::from(seed.id()),
                        BTreeSet::new(),
                    )
                    .await;
                let builder =
                    Kernel::operator(name, seed, relay, components, endpoint, directories)
                        .release(&hosts.release)
                        .proc(programs)
                        .clock(hosts.clock)
                        .seed(hosts.seed)
                        .sockets(hosts.reach(OPERATOR))
                        .ordered();
                anyhow::Ok(builder)
            }
            .boxed()
        })
    }

    /// Returns the machine the command runs on, with its kernels' state in `state` under its root
    /// and `terminal` as its terminal. The machine is the locket's Mac if the locket declares one,
    /// otherwise a Linux machine that is not a host.
    fn machine(&self, state: &str, terminal: Terminal) -> cli::Machine {
        cli::Machine {
            working: self.root.clone(),
            key: Ok(self.root.join(KEY)),
            user: Ok(USER.to_owned()),
            proc: Arc::new(Programs {
                machine: self.machine.clone(),
                root: self.root.clone(),
                hosts: Arc::downgrade(&self.hosts),
            }),
            root: self.root.clone(),
            state: Ok(self.root.join("state").join(state)),
            release: Ok(cli::Release {
                components: self.hosts.release.clone(),
            }),
            kernels: self.kernels(),
            terminal: Arc::new(terminal),
        }
    }

    /// Runs `verb` as `locket -C <directory> <verb>`, with its kernels' state in `state` and
    /// `input` as standard input. Returns how it ended and what it printed.
    async fn run(&self, state: &str, directory: &Path, verb: Verb, input: Vec<u8>) -> Shown {
        let terminal = Terminal {
            typed: Arc::clone(&self.typed),
            input,
            shown: Arc::default(),
        };
        let machine = self.machine(state, terminal.clone());
        let arguments = cli::Arguments {
            directory: Some(directory.to_owned()),
            verb,
        };
        // The command's future is boxed, so a test's own future does not hold its whole layout.
        let exit = Box::pin(cli::run(arguments, &machine)).await;
        shown(exit, &terminal.shown.lock())
    }

    /// Writes `contents` to the file `path` in the locket's directory. A `.secret` file is sealed
    /// by `locket seal`, with its value on standard input.
    ///
    /// # Panics
    ///
    /// Panics if the file cannot be written.
    async fn write(&self, path: &str, contents: &str) {
        if path.parse::<SecretFile>().is_ok() {
            self.seal(&self.files, path, contents).await;
        } else {
            let file = self.files.join(path);
            std::fs::create_dir_all(file.parent().expect("a file has a directory"))
                .expect("created");
            std::fs::write(file, contents).expect("the file is written");
        }
    }

    /// Seals `contents` as the file `path` with `locket -C <directory> seal <path>`, the value on
    /// standard input.
    ///
    /// # Panics
    ///
    /// Panics if `path` does not name a sealed file, or the command does not seal it.
    async fn seal(&self, directory: &Path, path: &str, contents: &str) {
        let verb = Verb::Seal {
            path: path.parse().expect("a sealed file's path"),
            from: None,
        };
        let shown = self.run(SEAL, directory, verb, contents.as_bytes().to_vec());
        let shown = shown.await;
        assert!(
            matches!(shown.exit, Ok(Exit::Converged)),
            "`{path}` is not sealed: {shown:?}"
        );
    }

    /// Returns the operator's kernel for the locket `locket`, started the way the command starts
    /// its own. The kernel is not a host; it uses the locket's key and the relay `relay`, and runs
    /// the components the command's kernel runs for the locket's accounts with the vendors' tokens
    /// `tokens`. Its state is in `operator` under the machine's root, separate from any run's
    /// state.
    ///
    /// # Panics
    ///
    /// Panics if the release declares no components, or the kernel does not start.
    async fn kernel(
        &self,
        locket: &Name,
        relay: Option<RelayUrl>,
        tokens: &BTreeMap<Name, String>,
    ) -> (Kernel, Database) {
        let configured = self.hosts.nix.locket();
        let release = cli::Release {
            components: self.hosts.release.clone(),
        };
        let release = release
            .definitions()
            .expect("the release defines its components");
        let components = manifest::command(&configured, &release, tokens).expect("the components");
        let seed = schema::test::root(self.hosts.seed).child(locket);
        let directories = Directories {
            root: self.root.clone(),
            state: self.root.join(OPERATOR).join(locket.as_str()),
        };
        let building = (self.kernels())(locket.clone(), seed, relay, components, directories);
        let builder = building.await.expect("the endpoint binds");
        let builder = builder.native(native::DATABASE, |kernel| {
            Database::new(kernel, Arc::new(InMemory::new()))
        });
        let kernel = builder.start().await.expect("the operator's kernel starts");
        let database = kernel.native::<Database>(&native::DATABASE);
        let database = database.expect("the kernel runs the database").clone();
        (kernel, database)
    }
}

/// Writes the release to `release`: each release component that `nix/gate` builds into
/// `target/components`, with `edge` ordering certificates from the ACME directory stand-in and
/// trusting its CA, `ca`, for the internet.
///
/// # Panics
///
/// Panics if a component is not built.
fn released(release: &Path, ca: &str) {
    let built = workspace().join("target/components");
    std::fs::create_dir_all(release).expect("the release's directory");
    for name in release_components() {
        let (from, to) = (built.join(&name), release.join(&name));
        std::fs::create_dir_all(&to).expect("the component's directory");
        for file in [schema::declaration::WASM, "world.wit"] {
            nix::symlink(&from.join(file), &to.join(file))
                .unwrap_or_else(|error| panic!("`{name}` is not built: {error}"));
        }
        let text = std::fs::read_to_string(from.join(manifest::Component::FILE))
            .unwrap_or_else(|error| panic!("`{name}`'s component.toml: {error}"));
        let text = if name == "edge" {
            edged(&text, ca)
        } else {
            text
        };
        std::fs::write(to.join(manifest::Component::FILE), text).expect("component.toml");
    }
}

/// Returns the name of each release component, that is, each crate of the tree's `components/`,
/// alone or in the directory of its area.
///
/// # Panics
///
/// Panics if a directory of `components/` cannot be read.
fn release_components() -> Vec<String> {
    let entries = |directory: &Path| -> Vec<PathBuf> {
        let entries = std::fs::read_dir(directory)
            .unwrap_or_else(|error| panic!("`{}` does not read: {error}", directory.display()));
        entries.flatten().map(|entry| entry.path()).collect()
    };
    let crate_of = |path: &PathBuf| path.join("Cargo.toml").is_file();
    let areas = entries(&workspace().join("components")).into_iter();
    let crates = areas.flat_map(|path| {
        if crate_of(&path) {
            vec![path]
        } else {
            entries(&path).into_iter().filter(crate_of).collect()
        }
    });
    let names = crates.map(|path| path.file_name().expect("a crate's name").to_owned());
    let mut names: Vec<String> = names
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Returns `text`, the `component.toml` of `edge`, changed to order certificates from the ACME
/// directory stand-in and to trust `ca` for the internet.
fn edged(text: &str, ca: &str) -> String {
    use toml::{Table, Value};
    let mut table: Table = text.parse().expect("edge's component.toml");
    let settings = table
        .entry("settings")
        .or_insert_with(|| Value::Table(Table::new()));
    let settings = settings.as_table_mut().expect("a table of settings");
    for (setting, value) in [
        ("directory", acme::url("directory")),
        ("roots", ca.to_owned()),
    ] {
        settings.insert(setting.to_owned(), Value::String(value));
    }
    toml::to_string(&table).expect("TOML")
}

/// Copies the directory `from` to `to`.
fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("the directory is created");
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

/// Returns the path of the built kernel guest `guest`.
fn guest_wasm(guest: &str) -> PathBuf {
    workspace()
        .join("target/wasm32-wasip3/release")
        .join(format!("guest_{}.wasm", guest.replace('-', "_")))
}

/// How a command ended and the text it wrote, without colour.
#[derive(Debug)]
pub struct Shown {
    /// How the command ended: its exit, or its refusal.
    pub exit: Result<Exit, Refusal>,
    /// The text the command wrote for a person to read.
    pub text: String,
}

/// A locket in one process.
pub struct Sim {
    seed: u64,
    root: Seed<Root>,
    locket: Name,
    hosts: Arc<Hosts>,
    /// The command, as a person runs it.
    command: Command,
    /// The operator's kernel, which sends the simulation's requests.
    operator: Kernel,
    /// The database the operator's kernel runs, through which the simulation reads.
    database: Database,
    vendors: Arc<Vendors>,
    /// The appends in flight of the simulation's ledgers, and the rare states its faults reached.
    counts: Arc<Counts>,
    /// The invariants the test breaks on purpose, each with the reason.
    broken: Arc<Mutex<BTreeMap<Invariant, &'static str>>>,
    /// The internet's services, served until the simulation and the check of its invariants end.
    _internet: Arc<AbortOnDropHandle<()>>,
    directory: Arc<tempfile::TempDir>,
}

impl fmt::Debug for Sim {
    /// Writes each running host with the serial of the declaration its kernel applies and its
    /// machine's state, followed by nix's builds.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "the simulation of seed {}", self.seed)?;
        for (host, kernel) in self.hosts.running() {
            let serial = kernel.declaration().map(|declaration| declaration.serial);
            writeln!(f, "{host}: at serial {serial:?}")?;
            writeln!(f, "  machine: {:?}", self.hosts.machine(&host).state())?;
        }
        writeln!(f, "builds: {:?}", self.hosts.nix.builds())
    }
}

/// A principal in a simulation that sends requests to the locket: the operator
/// ([`Sim::operator`]), a component on its host ([`Sim::component`]), or a stranger
/// ([`Sim::stranger`]). It sends from its own kernel, which identifies it to the receiving kernel.
#[derive(Debug, Clone)]
pub struct Client {
    kernel: Kernel,
    /// The component on its kernel that it sends as.
    sender: Name,
    /// The database as the component accesses it from its kernel.
    database: database::Client,
}

impl Client {
    /// Sends `request`, which carries no stream, to the component `to`, and returns the value of
    /// its response.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Client::request`].
    pub async fn call<R: Request>(
        &self,
        to: &Placement,
        request: R,
    ) -> schema::Result<R::Response> {
        let answer = self.request::<R>(to, request).await;
        answer.map(|message| message.value)
    }

    /// Sends `request` to the component `to`, on its host, or on the client's own kernel for the
    /// operator's site, and returns the response.
    ///
    /// # Errors
    ///
    /// Returns the function's `error`, and the kernel's errors as [`Kernel::request`] does:
    /// [`schema::Error::Retry`] if the host cannot be reached, and [`schema::Error::Reject`] if no
    /// route admits the request.
    pub async fn request<R: Request>(
        &self,
        to: &Placement,
        request: impl Into<Message<R>>,
    ) -> schema::Result<Message<R::Response>> {
        let host = to.site.host();
        let sent = self
            .kernel
            .request(&self.sender, host, &to.component, request);
        sent.await
    }

    /// Returns the database as the client's component accesses it from its kernel.
    #[must_use]
    pub fn database(&self) -> database::Client {
        self.database.clone()
    }

    /// Returns the topic of `E` as the client's component accesses it from its kernel.
    #[must_use]
    pub fn topic<E>(&self) -> Topic<E, database::Client> {
        Topic::from(self.database())
    }

    /// Publishes the declaration that `declare` hands over on `locket.declaration.v8`: its
    /// envelope as the event's value, and its body. Returns the event's offset.
    ///
    /// # Errors
    ///
    /// Returns the database's error.
    pub async fn publish(&self, declare: &Declare) -> Result<Offset, database::Error> {
        let body = Bytes::from(declare.body.clone());
        let put = Put {
            topic: Envelope::TOPIC,
            key: None,
            value: Some(schema::encode(&declare.envelope)),
            body: Some(futures::StreamExt::boxed(futures::stream::iter([Ok(body)]))),
            expected: None,
        };
        let appended = self.database.append(vec![put]).await?;
        appended.map_err(|conflict| schema::database::Error::Conflict(conflict).into())
    }
}

/// An event that records an attempt at finite work required by a declaration.
pub trait Attempted: Event {
    /// Returns the event as an attempt at its serial.
    fn attempt(&self) -> Attempt;
}

impl Attempted for Switch {
    fn attempt(&self) -> Attempt {
        Switch::attempt(self)
    }
}

impl Attempted for Build {
    fn attempt(&self) -> Attempt {
        Build::attempt(self)
    }
}

impl Sim {
    /// Starts the locket `locket`, as [`Builder::start`] does.
    pub async fn new(locket: Locket) -> Sim {
        Sim::builder(locket).start().await
    }

    /// Returns the builder of the locket `locket`, its file as nix evaluates it.
    pub fn builder(locket: Locket) -> Builder {
        Builder {
            locket,
            evaluations: Vec::new(),
            written: Vec::new(),
            apps: Vec::new(),
            locks: Vec::new(),
            acme: First::Lasting,
            undeclared: false,
            iroh: false,
            skewed: false,
        }
    }

    /// Returns the seed from which every key and all randomness are derived.
    #[must_use]
    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// Declares that the test breaks `invariant` on purpose, for the reason `because`, so the
    /// simulation is not checked for it once the test's body returns ([`each_seed`]).
    pub fn breaks(&self, invariant: Invariant, because: &'static str) {
        self.broken.lock().insert(invariant, because);
    }

    /// Returns a simulation that shares every part of this one, which keeps them until it is
    /// dropped, so [`each_seed`] can check the simulation after the test drops its own.
    fn shared(&self) -> Sim {
        Sim {
            seed: self.seed,
            root: schema::test::root(self.seed),
            locket: self.locket.clone(),
            hosts: Arc::clone(&self.hosts),
            command: self.command.clone(),
            operator: self.operator.clone(),
            database: self.database.clone(),
            vendors: Arc::clone(&self.vendors),
            counts: Arc::clone(&self.counts),
            broken: Arc::clone(&self.broken),
            _internet: Arc::clone(&self._internet),
            directory: Arc::clone(&self.directory),
        }
    }

    /// Checks each [`Invariant`] that the test does not break on purpose ([`Sim::breaks`]). The
    /// rules read from the database are checked only if the operator reads its topics within
    /// [`READ`], as it does unless the test left the primary stopped or cut off.
    /// [`Invariant::ActivatedOnce`] attributes each activation by the time of the primary's switch
    /// events, read on the primary's clock, so it is checked where each primary of a declaration
    /// seen applied has the same skew: always unless the hosts' clocks are skewed, and otherwise
    /// where one host was the primary.
    ///
    /// # Panics
    ///
    /// Panics with each breach found.
    async fn check(&self) {
        self.hosts.observe();
        let mut breaches = self.hosts.serials.backwards();
        let read = async {
            let diagnostics = self.read(&Diagnostic::TOPIC).await?;
            let switches = self.read(&Switch::TOPIC).await?;
            let certificates = self.read(&Certificate::TOPIC).await?;
            Some((diagnostics, switches, certificates))
        };
        match read.await {
            Some((diagnostics, switches, certificates)) => {
                breaches.extend(invariants::panicked(&diagnostics, &release_components()));
                let activations = self.hosts.activations();
                let primaries = self.hosts.serials.primaries().into_iter();
                let skews: BTreeSet<i64> = primaries.map(|host| self.hosts.skew(&host)).collect();
                match Vec::from_iter(skews).as_slice() {
                    skews @ ([] | [_]) => {
                        let skew = skews.first().copied().unwrap_or_default();
                        let twice = invariants::activated_twice(&switches, &activations, skew);
                        breaches.extend(twice);
                    }
                    _ => eprintln!(
                        "note: the primaries' clocks are skewed apart, so `{:?}`, which compares \
                         the primary's times with the simulation's, is not checked",
                        Invariant::ActivatedOnce
                    ),
                }
                breaches.extend(invariants::authors(&certificates));
            }
            None => eprintln!(
                "note: the database does not answer, so only `{:?}` is checked",
                Invariant::SerialsRise
            ),
        }
        if let Some(declaration) = self.running() {
            breaches.extend(self.forks(&declaration));
        }
        let broken = self.broken.lock().clone();
        let breaches: Vec<String> = (breaches.iter())
            .filter(|breach| !broken.contains_key(&breach.invariant()))
            .map(|breach| format!("{:?}: {breach}", breach.invariant()))
            .collect();
        assert!(
            breaches.is_empty(),
            "the simulation breaks its invariants:\n{}\n{self:?}",
            breaches.join("\n")
        );
    }

    /// Returns a breach of [`Invariant::Prefix`] for each follower of `declaration` that follows
    /// its primary and whose log is not a prefix of the primary's. It reads the followers' logs
    /// before the primary's, and checks nothing while the primary runs no primary's member.
    fn forks(&self, declaration: &Declaration) -> Vec<invariants::Breach> {
        let primary = &declaration.database;
        let following = (declaration.replicas.iter()).filter(|host| {
            let applied = self
                .hosts
                .kernel(host)
                .and_then(|kernel| kernel.declaration());
            applied.is_some_and(|applied| applied.database == *primary)
        });
        let followers = self.hosts.logs(following);
        let logs = self.hosts.logs([primary]);
        match logs.get(primary).filter(|log| !log.follower) {
            Some(log) => invariants::forks(&followers, (primary, log)),
            None => {
                eprintln!(
                    "note: `{primary}` runs no primary, so `{:?}` is not checked",
                    Invariant::Prefix
                );
                Vec::new()
            }
        }
    }

    /// Returns each record of `topic` as the operator reads them, or `None` if the database
    /// does not answer within [`READ`].
    async fn read(&self, topic: &TopicName) -> Option<Vec<Record>> {
        self.introduce();
        let database = self.database.client(Principal::Operator);
        let read = async {
            let subscription =
                Subscription::<(), database::Client>::new(&database, topic, None, Start::All);
            subscription.await?.stored().await
        };
        tokio::time::timeout(READ, read).await.ok()?.ok()
    }

    /// Returns the running declaration, as the command finds it: the newest of those stored in
    /// the state of the command's runs, by the operator's kernel, and by each running host.
    ///
    /// # Panics
    ///
    /// Panics if no declaration is stored, that is, if the locket was never deployed.
    #[must_use]
    pub fn declaration(&self) -> Declaration {
        self.running().expect("a declaration is kept")
    }

    /// Returns the running declaration, as [`Sim::declaration`] does; `None` if none is stored.
    /// Records the declaration each running kernel applies ([`Hosts::observe`]).
    fn running(&self) -> Option<Declaration> {
        self.hosts.observe();
        let id = self.root.child(&self.locket).id();
        let runs = std::fs::read_dir(self.command.root.join(STATE)).into_iter();
        let kept = runs.flatten().flatten().filter_map(|run| {
            let file = run
                .path()
                .join(self.locket.as_str())
                .join(native::KERNEL.as_str());
            let bytes = std::fs::read(file.join("declaration")).ok()?;
            let kept = schema::decode::<Vec<Signed>>(&bytes).ok()?;
            let mut opened = kept.iter().rev();
            opened.find_map(|signed| signed.open(&id).ok())
        });
        let kernels = self
            .hosts
            .running()
            .into_values()
            .chain([self.operator.clone()]);
        let applied =
            kernels.filter_map(|kernel| kernel.declaration().map(|applied| (*applied).clone()));
        kept.chain(applied)
            .max_by_key(|declaration| declaration.serial)
    }

    /// Returns the running declaration edited by `edit` and signed by the locket's key, as the
    /// request that hands it to a kernel, without sending it anywhere. Use it only for a
    /// declaration that no files can produce, such as a newer serial that changes nothing, an
    /// older serial, or a component that no flake builds. A test whose declaration can be written
    /// as files writes them and deploys instead. A test sends the result to a kernel, or publishes
    /// it with the operator's [`Client::publish`].
    ///
    /// # Panics
    ///
    /// Panics if no declaration is stored.
    #[must_use]
    pub fn edited(&self, edit: impl FnOnce(&mut Declaration)) -> Declare {
        let mut declaration = self.declaration();
        edit(&mut declaration);
        self.sign(&declaration).into()
    }

    /// Returns `declaration` signed by the locket's key.
    fn sign(&self, declaration: &Declaration) -> Signed {
        Envelope::seal(declaration, &self.root.child(&self.locket))
    }

    /// Edits the locket's file, as nix evaluates it, as a person edits `locket.nix`.
    pub fn configure(&self, edit: impl FnOnce(&mut Locket)) {
        self.hosts.nix.configure(edit);
    }

    /// Writes `contents` to the file `path` in the locket's directory. A `.secret` file is sealed
    /// by `locket seal`, with its value on standard input.
    ///
    /// # Panics
    ///
    /// Panics if the file cannot be written.
    pub async fn write(&self, path: &str, contents: &str) {
        self.command.write(path, contents).await;
    }

    /// Seals `contents` as the file `path` of the locket's directory, as [`Sim::write`] does, but
    /// with `locket seal` run in `directory`, a subdirectory of the locket's directory.
    ///
    /// # Panics
    ///
    /// Panics if `path` does not name a sealed file, or the command does not seal it.
    pub async fn seal_in(&self, directory: &str, path: &str, contents: &str) {
        let directory = self.command.files.join(directory);
        std::fs::create_dir_all(&directory).expect("the subdirectory is created");
        self.command.seal(&directory, path, contents).await;
    }

    /// Locks the input `input` of the locket's flake to the flake `source` in `flake.lock`, as
    /// `nix flake update` does when the input moves.
    pub fn lock(&self, input: &str, source: &str) {
        nix::lock(&self.command.files, input, source);
    }

    /// Replaces the WebAssembly of the release's component `component` with bytes that are not a
    /// component. Each instance already running keeps running, and a kernel that loads the
    /// component afterwards fails to compile it.
    ///
    /// # Panics
    ///
    /// Panics if the file cannot be replaced.
    pub fn break_release(&self, component: &str) {
        let file = (self.hosts.release.join(component)).join(schema::declaration::WASM);
        let replaced = std::fs::remove_file(&file).and_then(|()| std::fs::write(&file, b"broken"));
        replaced.unwrap_or_else(|error| panic!("failed to replace `{}`: {error}", file.display()));
    }

    /// Types `line` at the command's terminal, for the next run that asks a question. A run that
    /// asks a question when no line has been typed has no terminal.
    pub fn type_line(&self, line: &str) {
        self.command.typed.lock().push_back(line.to_owned());
    }

    /// Runs the command `verb` in the locket's directory, as `locket -C <files> <verb>`, with no
    /// standard input. Returns how it ended and what it printed.
    pub async fn run(&self, verb: Verb) -> Shown {
        let files = &self.command.files;
        self.command.run(STATE, files, verb, Vec::new()).await
    }

    /// Runs the command `verb` as [`Sim::run`] does, and interrupts it once `after` passes, as
    /// Ctrl-C does: the run is dropped at whatever point it has reached, with its kernel. Returns
    /// how it ended if it ended before then.
    pub async fn interrupt(&self, verb: Verb, after: Duration) -> Option<Shown> {
        tokio::time::timeout(after, self.run(verb)).await.ok()
    }

    /// Deploys the locket's files as `locket deploy --yes` does, and returns what it printed.
    ///
    /// # Panics
    ///
    /// Panics if the deploy does not converge. A test of a deploy with a different outcome runs
    /// [`Verb::Deploy`] with [`Sim::run`].
    pub async fn deploy(&self) -> Shown {
        let deploy = Verb::Deploy {
            locket: None,
            yes: true,
        };
        let shown = self.run(deploy).await;
        assert!(
            matches!(shown.exit, Ok(Exit::Converged)),
            "the deploy does not converge: {shown:?}\n{self:?}"
        );
        shown
    }

    /// Returns the endpoint id of `site` on the network: a host's, or for [`schema::OPERATOR`] the
    /// operator's, which the operator's kernel and each run of the command share.
    fn id(&self, site: &Name) -> EndpointId {
        let locket = self.root.child(&self.locket);
        match *site == schema::OPERATOR {
            true => EndpointId::from(locket.id()),
            false => EndpointId::from(locket.child(site).id()),
        }
    }

    /// Partitions `a` from `b`, each a host or the operator's site, [`schema::OPERATOR`].
    pub fn partition(&self, a: &Name, b: &Name) {
        self.hosts.network.partition(self.id(a), self.id(b));
    }

    /// Heals the partition between `a` and `b`.
    pub fn heal(&self, a: &Name, b: &Name) {
        self.hosts.network.heal(self.id(a), self.id(b));
    }

    /// Runs a schedule of faults over `sites`, drawn from the seed, until [`Faults::end`]. A site
    /// is a host, or the operator's, [`schema::OPERATOR`], which the schedule partitions but never
    /// stops.
    #[must_use]
    pub fn faults(&self, sites: &[Name]) -> Faults {
        let ids = sites.iter().map(|site| (site.clone(), self.id(site)));
        let (hosts, counts) = (Arc::clone(&self.hosts), Arc::clone(&self.counts));
        Faults::new(hosts, ids.collect(), self.seed, counts)
    }

    /// Returns the host `host`, accessed as its machine.
    #[must_use]
    pub fn host(&self, host: &Name) -> Host {
        Host::new(Arc::clone(&self.hosts), host.clone())
    }

    /// Returns the operator, which accesses the locket as the command does: through the
    /// operator's kernel, which first receives the running declaration ([`Sim::declaration`]).
    #[must_use]
    pub fn operator(&self) -> Client {
        self.introduce();
        Client {
            kernel: self.operator.clone(),
            sender: native::KERNEL,
            database: self.database.client(Principal::Operator),
        }
    }

    /// Returns the component of `placement`, which accesses the locket from its host's kernel,
    /// or, at the operator's site, from the operator's kernel, which first receives the running
    /// declaration ([`Sim::declaration`]).
    ///
    /// # Panics
    ///
    /// Panics if the host's kernel is not running.
    #[must_use]
    pub fn component(&self, placement: &Placement) -> Client {
        let Site::Host(host) = &placement.site else {
            self.introduce();
            return Client {
                kernel: self.operator.clone(),
                sender: placement.component.clone(),
                database: self
                    .database
                    .client(Principal::Component(placement.clone())),
            };
        };
        let kernel = self.hosts.kernel(host);
        let database = self.hosts.database(host);
        let (Some(kernel), Some(database)) = (kernel, database) else {
            panic!("`{host}`'s kernel does not run");
        };
        Client {
            kernel,
            sender: placement.component.clone(),
            database: database.client(Principal::Component(placement.clone())),
        }
    }

    /// Returns the time of the simulation's wall clock, which every kernel reads. It starts at
    /// [`EPOCH`] and then advances with tokio's clock.
    #[must_use]
    pub fn now(&self) -> Duration {
        wasmtime_wasi::HostWallClock::now(&self.hosts.clock)
    }

    /// Sends `request` to the edge's HTTPS port for the name in its authority, once the edge
    /// presents a certificate for that name issued by the ACME directory's CA ([`Tcp::tls`]).
    /// Returns the response.
    ///
    /// # Panics
    ///
    /// Panics if the request names no host, the edge does not present such a certificate within
    /// [`WAIT`], or the edge does not respond.
    pub async fn https(&self, request: http::Request<Bytes>) -> http::Response<Bytes> {
        let name = request
            .uri()
            .host()
            .expect("a request names its host")
            .to_owned();
        let tls = self.until(async || self.tcp(443).await.tls(&name).await.ok());
        tls.await.request(request).await
    }

    /// Connects to port `port` of the first edge of the running declaration, as a client on the
    /// internet, once it is listening ([`Sim::connect`]).
    ///
    /// # Panics
    ///
    /// Panics if the locket has no edge, or nothing listens on the port within [`WAIT`].
    pub async fn tcp(&self, port: u16) -> Tcp {
        let declaration = self.declaration();
        let edge = declaration.edges.first().expect("the locket has an edge");
        let address = self.hosts.addresses(edge).into_iter().next();
        let address = address.expect("an edge has an address");
        self.connect(SocketAddr::new(address, port)).await
    }

    /// Connects to `address` from [`CLIENT`], a client on the internet, once something listens
    /// there, and returns the connection.
    ///
    /// # Panics
    ///
    /// Panics if nothing listens at `address` within [`WAIT`].
    pub async fn connect(&self, address: SocketAddr) -> Tcp {
        let net = &self.hosts.internet.net;
        let connected = self
            .until(async || net.connect(CLIENTS, address).ok())
            .await;
        Tcp::new(connected, self.trusted())
    }

    /// Returns a verifier for certificates issued by the ACME directory's CA.
    fn trusted(&self) -> Arc<Trusted> {
        Arc::new(Trusted::new(&self.vendors.acme.ca()))
    }

    /// Sends the running declaration ([`Sim::declaration`]) to the operator's kernel if it has an
    /// older one or none, as the command's kernel receives the one the command finds.
    fn introduce(&self) {
        if let Some(newest) = self.running() {
            let kept = self.operator.declaration().map(|kept| kept.serial);
            if kept.is_none_or(|kept| kept < newest.serial) {
                drop(self.operator.declare(self.sign(&newest)));
            }
        }
    }

    /// Returns each event that the operator's subscription to `topic` from `start` yields before
    /// its first bookmark, that is, the topic's current contents.
    ///
    /// # Panics
    ///
    /// Panics if the database refuses the operator, or if [`WAIT`] passes first.
    async fn stored(&self, topic: &TopicName, start: Start) -> Vec<Record> {
        self.introduce();
        let database = self.database.client(Principal::Operator);
        let read = async {
            let subscription =
                Subscription::<(), database::Client>::new(&database, topic, None, start);
            subscription.await?.stored().await
        };
        let read = tokio::time::timeout(WAIT, read).await;
        let read = read.unwrap_or_else(|_| {
            panic!("the database sent no bookmark within {WAIT:?}\n{self:?}");
        });
        read.expect("the database admits the operator")
    }

    /// Returns the newest event for each key in `E`'s topic.
    ///
    /// # Panics
    ///
    /// Panics if the database refuses the operator or holds no bookmark within [`WAIT`], or if
    /// an event of the topic is not an `E`.
    pub async fn table<E>(&self) -> BTreeMap<E::Key, E>
    where
        E: Event,
        E::Key: std::str::FromStr + Ord,
    {
        let newest = self.stored(&E::TOPIC, Start::Newest).await.into_iter();
        let rows = newest.filter_map(|event| {
            let key = event.key.as_deref()?.parse().ok()?;
            Some((key, event.decode::<E>().expect("an `E`").value?))
        });
        rows.collect()
    }

    /// Calls `holds` every 100 ms of simulated time and returns its value once it is `Some`.
    ///
    /// # Panics
    ///
    /// Panics with the simulation's state if [`WAIT`] passes first.
    pub async fn until<T>(&self, mut holds: impl AsyncFnMut() -> Option<T>) -> T {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            self.hosts.observe();
            if let Some(value) = holds().await {
                return value;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the condition is unmet after {WAIT:?}\n{self:?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Returns the state of `placement` in its host's newest status once `holds` returns true
    /// for it.
    ///
    /// # Panics
    ///
    /// Panics with the simulation's state if [`WAIT`] passes first.
    pub async fn state(&self, placement: &Placement, holds: impl Fn(&State) -> bool) -> State {
        self.until(async || {
            let status = self.status(placement.site.host()?).await?;
            let state = status.components.get(&placement.component)?;
            holds(state).then(|| state.clone())
        })
        .await
    }

    /// Returns the newest status that `host`'s kernel has published in the database, or `None`
    /// before it has published one.
    pub async fn status(&self, host: &Name) -> Option<Status> {
        self.table::<Status>().await.remove(host)
    }

    /// Waits until each running host has published, in the database, a status that applies the
    /// newest declaration and runs each component placed on it.
    pub async fn settled(&self) {
        self.until(async || {
            let serial = self.declaration().serial;
            let published = self.table::<Status>().await;
            let settled = self.hosts.running().iter().all(|(host, _)| {
                published.get(host).is_some_and(|status| {
                    let runs = status.components.values();
                    status.serial == Some(serial)
                        && runs.into_iter().all(|state| *state == State::Running)
                })
            });
            settled.then_some(())
        })
        .await;
    }

    /// Starts appending a line from `site` every 100 ms, and records each acknowledged append. The
    /// operator's site, [`schema::OPERATOR`], appends from the operator's kernel. A host appends as
    /// its kernel, while it runs, so the appends of a host that is not the primary are forwarded
    /// to the primary.
    #[must_use]
    pub fn ledger(&self, site: &Name) -> Ledger {
        self.introduce();
        let (author, database) = self.appender(site, &native::KERNEL);
        Ledger::new(author, database, Arc::clone(&self.counts))
    }

    /// Returns the author that appends from `site` and the database it appends through, which it
    /// returns before each append, if any. The operator's site, [`schema::OPERATOR`], appends as
    /// the operator, through the operator's kernel. A host appends as its component `component`,
    /// through its kernel while it runs.
    fn appender(&self, site: &Name, component: &Name) -> Appender {
        if *site == schema::OPERATOR {
            let database = self.database.clone();
            return (
                Principal::Operator,
                Box::new(move || Some(database.clone())),
            );
        }
        let author = Principal::Component(Placement {
            component: component.clone(),
            site: Site::Host(site.clone()),
        });
        let (hosts, host) = (Arc::clone(&self.hosts), site.clone());
        (author, Box::new(move || hosts.database(&host)))
    }

    /// Asserts that the database stores each line that `ledger` appended and the database
    /// acknowledged exactly once, in order. Stops `ledger`.
    ///
    /// # Panics
    ///
    /// Panics if a line is missing, appears twice, or is out of order.
    pub async fn assert_ledger(&self, ledger: Ledger) {
        let acknowledged = ledger.stop();
        let records = self.records(&Diagnostic::TOPIC).await;
        assert_eq!(
            acknowledged.found(&records),
            acknowledged.counts,
            "every acknowledged line is stored once, in order"
        );
    }

    /// Counts, for the soak, how often this run's faults and ledgers reached each of `states`.
    /// Where `LOCKET_REACHED` names a file, it appends a line to it for each state: the test's
    /// name, the state, and its count. `nix/soak` fails where a state's count, summed over the
    /// seeds of a round, is zero.
    ///
    /// # Panics
    ///
    /// Panics if the file cannot be written.
    pub fn count(&self, states: &[Reached]) {
        self.counts.write(states);
    }

    /// Counts `state`, which the test itself observed, once more, for [`Sim::count`].
    pub fn reach(&self, state: Reached) {
        self.counts.reach(state);
    }

    /// Starts appending conditional puts to the keys of `topic` from each of `sites`, as
    /// [`Sim::ledger`] appends from a site, and records each append's call and answer
    /// ([`History`]). A host appends as its component `component`, which writes `topic`.
    #[must_use]
    pub fn history(&self, topic: &TopicName, sites: &[Name], component: &Name) -> History {
        self.introduce();
        let appenders = sites.iter().map(|site| self.appender(site, component));
        let counts = Arc::clone(&self.counts);
        History::start(topic, appenders.collect(), self.seed, counts)
    }

    /// Stops `history`, then asserts that the events of its topic are one history of its
    /// appends: each acknowledged append is stored once, at its offset; no refused append is
    /// stored, and no other append twice; an append acknowledged before another was called is
    /// stored before it; and each event's condition matches its key's previous event.
    ///
    /// # Panics
    ///
    /// Panics with each breach of the history.
    pub async fn assert_history(&self, history: History) {
        let topic = history.topic().clone();
        let calls = history.stop();
        let records = self.records(&topic).await;
        let breaches = history::breaches(&records, &calls);
        assert!(
            breaches.is_empty(),
            "the database's order breaks the history of {} appends:\n{}",
            calls.len(),
            breaches.join("\n")
        );
    }

    /// Returns the newest event for `key` once it records an ended attempt at `serial`, such as a
    /// host's switch, a derivation's build, or a hostname's order.
    ///
    /// # Panics
    ///
    /// Panics with the simulation's state if [`WAIT`] passes first.
    pub async fn ended<E>(&self, key: &E::Key, serial: u64) -> E
    where
        E: Attempted,
        E::Key: std::str::FromStr + Ord,
    {
        self.until(async || {
            let event = self.table::<E>().await.remove(key)?;
            let attempt = event.attempt();
            (attempt.serial == serial && attempt.ended).then_some(event)
        })
        .await
    }

    /// Returns each record of `topic`, in order, with its offset, key, author and time, as the
    /// operator reads them.
    pub async fn records(&self, topic: &TopicName) -> Vec<Record> {
        self.stored(topic, Start::All).await
    }

    /// Starts the kernel of a machine that has the locket's key but whose host the declaration
    /// does not list, gives it the running declaration, and returns the kernel as a principal.
    /// This principal is a stranger, not a member, and each host it connects to rejects the
    /// connection.
    ///
    /// # Panics
    ///
    /// Panics if no declaration is stored, or the kernel does not start.
    pub async fn stranger(&self) -> Client {
        let host = Name::from_static(STRANGER);
        let names = Names {
            locket: self.locket.clone(),
            host: host.clone(),
        };
        let credential = Credential::new(&self.root, names, None);
        let seed = credential.seed();
        let endpoint = self
            .hosts
            .endpoint(
                seed.endpoint_key(),
                EndpointId::from(seed.id()),
                BTreeSet::new(),
            )
            .await;
        let directory = self.directory().join("strangers").join(host.as_str());
        let directories = Directories {
            root: directory.join("root"),
            state: directory.join("state"),
        };
        let kernel = Kernel::host(credential, endpoint, directories)
            .native(native::DATABASE, |kernel| {
                Database::new(kernel, Arc::new(InMemory::new()))
            })
            .clock(self.hosts.clock)
            .seed(self.seed)
            .ordered()
            .start()
            .await
            .expect("the stranger's kernel starts");
        kernel
            .declare(self.sign(&self.declaration()))
            .expect("the stranger holds the declaration");
        let database = kernel.native::<Database>(&native::DATABASE);
        let database = database.expect("the kernel runs the database").clone();
        let sender = native::KERNEL;
        let principal = Principal::Component(Placement {
            component: sender.clone(),
            site: Site::Host(host),
        });
        let database = database.client(principal);
        Client {
            kernel,
            sender,
            database,
        }
    }

    /// Connects to port `port` of `host`'s loopback address, as software of the host does, once
    /// something listens there, and returns the connection.
    ///
    /// # Panics
    ///
    /// Panics if nothing listens on the port within [`WAIT`].
    pub async fn loopback(&self, host: &Name, port: u16) -> Tcp {
        let net = &self.hosts.internet.net;
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let connected = self
            .until(async || net.connect(host.as_str(), address).ok())
            .await;
        Tcp::new(connected, self.trusted())
    }

    /// Listens on port `port` of `host`'s loopback, as a module's service on the host does, and
    /// returns the next connection unread, starting with the PROXY header if the edge wrote one.
    ///
    /// # Panics
    ///
    /// Panics if the port is taken, or no connection arrives within [`WAIT`].
    pub async fn backend(&self, host: &Name, port: u16) -> Tcp {
        let net = &self.hosts.internet.net;
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let listener = net.listen(host.as_str(), address);
        let mut listener = listener.expect("the service's port binds");
        let accepted = tokio::time::timeout(WAIT, listener.accepted.next()).await;
        let connection = accepted.expect("a connection arrives");
        let connection = connection.expect("a listener does not end");
        Tcp::new(connection.expect("it is accepted"), self.trusted())
    }

    /// Holds port `port` of `host`'s loopback address once it is free, as another program of the
    /// host does, until the returned [`Held`] is dropped.
    ///
    /// # Panics
    ///
    /// Panics if the port is not free within [`WAIT`].
    pub async fn hold(&self, host: &Name, port: u16) -> Held {
        let net = &self.hosts.internet.net;
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let listener = self.until(async || net.listen(host.as_str(), address).ok());
        Held {
            _listener: listener.await,
        }
    }

    /// Returns nix, which every host and the command run.
    #[must_use]
    pub fn nix(&self) -> &Nix {
        &self.hosts.nix
    }

    /// Returns the Cloudflare account stored by its stand-in.
    pub fn cloudflare(&self) -> MutexGuard<'_, Cloudflare> {
        self.vendors.cloudflare.lock()
    }

    /// Returns the Google Cloud project stored by its stand-in.
    pub fn google(&self) -> MutexGuard<'_, Google> {
        self.vendors.google.lock()
    }

    /// Returns the GitHub owner stored by its stand-in.
    pub fn github(&self) -> MutexGuard<'_, Github> {
        self.vendors.github.lock()
    }

    /// Returns the DNS stand-in's records, and each address a kernel sent a request to.
    pub fn dns(&self) -> MutexGuard<'_, Dns> {
        self.vendors.dns.lock()
    }

    /// Returns the ACME directory stand-in.
    #[must_use]
    pub fn acme(&self) -> &Directory {
        &self.vendors.acme
    }

    /// Returns the directory of the simulation's files. Each host's files are under
    /// `hosts/<host>`, and the command's root is under `command`.
    fn directory(&self) -> &Path {
        self.directory.path()
    }
}

/// Returns how a command ended, given its result `exit` and its output `out`, and the output
/// without colour.
///
/// # Panics
///
/// Panics if the command failed with an error other than a [`Refusal`].
fn shown(exit: anyhow::Result<Exit>, out: &[u8]) -> Shown {
    let text = anstream::adapter::strip_str(&String::from_utf8_lossy(out)).to_string();
    let exit = exit.map_err(|error| match error.downcast::<Refusal>() {
        Ok(refusal) => refusal,
        Err(error) => panic!("the command failed: {error:#}\n{text}"),
    });
    Shown { exit, text }
}

/// A port of a host's loopback address that a test holds ([`Sim::hold`]), until it is dropped.
pub struct Held {
    _listener: internet::Listener,
}

impl fmt::Debug for Held {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Held").finish_non_exhaustive()
    }
}

/// A connection on the simulation's network, either from a client to the edge ([`Sim::connect`])
/// or from the edge to a module's service ([`Sim::backend`]). It runs over TLS once [`Tcp::tls`]
/// opens it.
pub struct Tcp {
    stream: Box<dyn Stream>,
    local: SocketAddr,
    peer: SocketAddr,
    /// The first certificate the peer presented, if TLS was opened.
    presented: Option<CertificateDer<'static>>,
    trusted: Arc<Trusted>,
}

/// The byte stream of a [`Tcp`]: plain TCP, or TLS over TCP.
trait Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Stream for T {}

impl fmt::Debug for Tcp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tcp")
            .field("local", &self.local)
            .field("peer", &self.peer)
            .field("tls", &self.presented.is_some())
            .finish_non_exhaustive()
    }
}

impl Tcp {
    /// Returns `connection`, whose TLS trusts the certificates `trusted` verifies.
    fn new(connection: internet::Connection, trusted: Arc<Trusted>) -> Tcp {
        Tcp {
            stream: Box::new(connection.io),
            local: connection.local,
            peer: connection.peer,
            presented: None,
            trusted,
        }
    }

    /// Returns the address of this end of the connection.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    /// Returns the address of the other end of the connection.
    #[must_use]
    pub fn peer_addr(&self) -> SocketAddr {
        self.peer
    }

    /// Opens TLS over the connection as a client for `name`, offering HTTP/1.1 and trusting the
    /// ACME directory's CA, and returns the TLS connection.
    ///
    /// # Errors
    ///
    /// Returns the handshake's error if the peer does not present a certificate issued by the CA
    /// for `name`.
    ///
    /// # Panics
    ///
    /// Panics if `name` is not a DNS name.
    pub async fn tls(self, name: &str) -> std::io::Result<Tcp> {
        let verifier: Arc<dyn rustls::client::danger::ServerCertVerifier> =
            Arc::clone(&self.trusted) as _;
        let connector = TlsConnector::from(Arc::new(acme::client(verifier, b"http/1.1")));
        let server = ServerName::try_from(name.to_owned()).expect("a DNS name");
        let tls = connector.connect(server, self.stream).await?;
        let presented = tls.get_ref().1.peer_certificates().and_then(<[_]>::first);
        Ok(Tcp {
            presented: presented.map(|certificate| certificate.clone().into_owned()),
            stream: Box::new(tls),
            ..self
        })
    }

    /// Returns the first certificate the peer presented, if TLS is open.
    #[must_use]
    pub fn presented(&self) -> Option<&CertificateDer<'static>> {
        self.presented.as_ref()
    }

    /// Writes `bytes` to the connection.
    ///
    /// # Panics
    ///
    /// Panics if the connection fails.
    pub async fn write(&mut self, bytes: &[u8]) {
        self.stream
            .write_all(bytes)
            .await
            .expect("the bytes are written");
        self.stream.flush().await.expect("the bytes are flushed");
    }

    /// Reads the next `length` bytes of the connection.
    ///
    /// # Panics
    ///
    /// Panics if the connection fails or ends first.
    pub async fn read(&mut self, length: usize) -> Vec<u8> {
        let mut read = vec![0; length];
        let filled = self.stream.read_exact(&mut read).await;
        filled.expect("the bytes are read");
        read
    }

    /// Sends `request` over the connection as HTTP/1.1, and returns the response.
    ///
    /// # Panics
    ///
    /// Panics if the peer does not respond.
    pub async fn request(self, request: http::Request<Bytes>) -> http::Response<Bytes> {
        let request = request.map(Full::new);
        let answer = acme::exchange(self.stream, request).await;
        let (status, headers, body) = answer.expect("an answer");
        let mut response = http::Response::new(body);
        *response.status_mut() = status;
        *response.headers_mut() = headers;
        response
    }
}
