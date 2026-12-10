//! The simulation suite: a person's locket deployed and run on the test locket, under faults,
//! each scenario run for each seed of `LOCKET_SEEDS` and named as the rule it states.
//!
//! The locket is the fixture of `simulation/files`: a Mac that builds, brought in by the first
//! deploy run on it; its guest, which builds the Linux systems and the app, brought with its
//! credential; and a cloud machine, the store host and the edge, which Google Cloud makes. The
//! cloud machine serves the app `site` at `example.org` and a mail server's ports, and reads a
//! sealed file. Accounts are stated for `cloudflare` and `google-cloud`, whose APIs are the
//! stand-ins of [`vendors`]; the ACME directory is [`common::acme`]'s. nix is [`common::nix`]: it
//! answers the evaluation the fixture's files would give, builds into the builder's store, and is
//! each host's machine.
//!
//! The kernels are one process: the edge's ports are free ports of loopback, its public mail
//! ports too, and `nix-cache` runs in the command alone, since every host's would hold one port of
//! loopback. Each scenario ends with the same three checks ([`Simulation::converged`]): every host
//! runs the newest declaration, `locket status` exits 0 and shows it, and every event the ledger
//! appended and was acknowledged is in the log once, in order.

mod common;
mod vendors;

use std::collections::BTreeMap;
use std::fmt::Display;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use common::acme::{ACME, Directory, First};
use common::nix::{App, Nix, output, path};
use common::{copy, free, name, source, wasm};
use expect_test::{Expect, expect};
use futures::FutureExt as _;
use identity::{Root, Seed};
use kernel::Directories;
use kernel::test::{EPOCH, Hosts, Locket, Paused, Programs};
use locket_cli::files;
use locket_cli::follow::QUIET;
use locket_cli::status::Shown;
use locket_cli::{Command, Exit, Machine, Options, Release, Within};
use log::{Offset, Put};
use manifest::SecretFile;
use schema::certificate::{self, Certificate};
use schema::declaration::Signed;
use schema::kernel::{Diagnostic, Status};
use schema::nix::{Run, Switch};
use schema::{Event as _, Principal};
use serde_json::{Value, json};
use tokio_util::task::AbortOnDropHandle;

use crate::vendors::{ADDRESS, Cloudflare, Google, PROJECT, SERVICE_ACCOUNT_KEY, disk, frame};

/// The Mac.
const MAC: &str = "mac";

/// The Mac's guest.
const GUEST: &str = "guest";

/// The cloud machine.
const CLOUD: &str = "cloud";

/// The app's name.
const SITE: &str = "example.org";

/// The mail server's name.
const MAIL: &str = "mail.example.org";

/// The app's flake.
const FLAKE: &str = "github:example/site";

/// The components of the release.
const RELEASE: [&str; 9] = [
    "deploy",
    "nix",
    "nix-cache",
    "nixos",
    "nix-darwin",
    "secrets",
    "reverse-proxy",
    "cloudflare",
    "google-cloud",
];

/// The paths every host's image holds, which the release's grants name.
const PATHS: [&str; 4] = [
    "/nix/store",
    "/proc/sys/kernel/random",
    "/run/secrets",
    "/var/log/locket",
];

/// The seeds a scenario runs for: `LOCKET_SEEDS`, comma-separated, or a fixed few.
fn seeds() -> Vec<u64> {
    std::env::var("LOCKET_SEEDS").map_or_else(
        |_| vec![1, 2, 3],
        |seeds| {
            seeds
                .split(',')
                .map(|seed| seed.trim().parse().expect("a seed is a number"))
                .collect()
        },
    )
}

/// Runs `scenario` for each seed, each on a simulation of its own; a failure names its seed.
async fn each<F, R>(scenario: F)
where
    F: Fn(Simulation) -> R,
    R: Future<Output = ()>,
{
    for seed in seeds() {
        let simulation = Simulation::new(seed).await;
        let ran = AssertUnwindSafe(scenario(simulation)).catch_unwind().await;
        if let Err(panic) = ran {
            let reason = panic
                .downcast::<String>()
                .map(|reason| *reason)
                .or_else(|panic| panic.downcast::<&str>().map(|reason| (*reason).to_owned()))
                .unwrap_or_else(|_| "a panic".to_owned());
            panic!("seed {seed}: {reason}");
        }
    }
}

/// What a command wrote, shared with the simulation as it writes.
#[derive(Clone, Default)]
struct Written(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Written {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("the output").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Written {
    /// Returns what was written, without colour.
    fn text(&self) -> String {
        let bytes = self.0.lock().expect("the output").clone();
        anstream::adapter::strip_str(&String::from_utf8_lossy(&bytes)).to_string()
    }
}

/// Returns `configuration` as nix prints it of a host: its system's derivation `system`,
/// `platform`, the names it serves, the ports its firewall admits, and the sealed files it reads.
fn configuration(system: &str, platform: &str, network: Value, services: &[&str]) -> Value {
    json!({
        "system": system,
        "platform": platform,
        "requirements": {
            "network": network,
            "firewall": { "tcp": [], "udp": [] },
            "secrets": { "services": services, "users": {} },
        },
    })
}

/// The command's clock: tokio's time from the test locket's epoch, and ahead by each span a
/// scenario passes ([`Simulation::pass`]), as quiet the command waits through.
#[derive(Clone)]
struct Passing {
    paused: Paused,
    ahead: Arc<Mutex<Duration>>,
}

impl kernel::Clock for Passing {
    fn now(&self) -> Duration {
        self.paused.now() + *self.ahead.lock().expect("the clock")
    }

    fn monotonic(&self) -> Duration {
        self.paused.monotonic() + *self.ahead.lock().expect("the clock")
    }
}

/// A ledger: an operator appending to `locket:diagnostic@1` while a scenario runs, each line its
/// count, which records each append acknowledged.
struct Ledger {
    acknowledged: Arc<Mutex<Vec<u64>>>,
    _appending: AbortOnDropHandle<()>,
}

/// The component the ledger's lines name.
const LEDGER: &str = "ledger";

impl Ledger {
    /// Starts appending as the operator through `kernel`, an operator's kernel of `locket`, one
    /// line each 100 ms of tokio's time.
    fn start(locket: Arc<Locket>, kernel: kernel::Kernel) -> Ledger {
        let acknowledged: Arc<Mutex<Vec<u64>>> = Arc::default();
        let recorded = Arc::clone(&acknowledged);
        let appending = tokio::spawn(async move {
            let log = kernel.log().by(Principal::Operator);
            for count in 0_u64..=u64::MAX {
                declared(&locket, &kernel);
                let line = Diagnostic {
                    host: name(LEDGER),
                    component: name(LEDGER),
                    line: count.to_string(),
                };
                let put = Put {
                    topic: Diagnostic::TOPIC,
                    key: String::new(),
                    value: Some(schema::encode(&line)),
                    when: None,
                };
                if log.append(vec![put]).await.is_ok() {
                    recorded.lock().expect("the ledger").push(count);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
        Ledger {
            acknowledged,
            _appending: AbortOnDropHandle::new(appending),
        }
    }

    /// Returns the counts acknowledged.
    fn acknowledged(&self) -> Vec<u64> {
        self.acknowledged.lock().expect("the ledger").clone()
    }
}

/// The fixture's locket on a test locket, the command's machine and directories, and the
/// stand-ins of what it reaches.
struct Simulation {
    locket: Arc<Locket>,
    nix: Nix,
    cloudflare: Arc<Mutex<Cloudflare>>,
    acme: Arc<Directory>,
    directory: tempfile::TempDir,
    /// The mail server's public ports, as the fixture states 25 and 993.
    mail: [u16; 2],
    ledger: Mutex<Option<Ledger>>,
    /// What the command running now has written.
    written: Mutex<Written>,
    /// The operator's kernel the simulation reads the log and appends the ledger through.
    reader: kernel::Kernel,
    /// The command's clock.
    clock: Passing,
}

impl Simulation {
    /// Returns the simulation of `seed`: the Mac and its guest wait for a declaration, the
    /// cloud machine is not made, and the command's directory holds the fixture's files with
    /// their sealed files sealed under the key.
    async fn new(seed: u64) -> Simulation {
        let (https, http, mail) = (free(), free(), [free(), free()]);
        let cloudflare = Arc::new(Mutex::new(Cloudflare::default()));
        let google = Arc::new(Mutex::new(Google::default()));
        let acme = Arc::new(Directory::new(First::Lasting, vec![https]));
        let mut builder = Locket::builder()
            .seed(seed)
            .undeclared(MAC)
            .undeclared(GUEST)
            .paths(&PATHS)
            .file(
                "/proc/sys/kernel/random/boot_id",
                b"5f0bcc3a-1c8e-4c19-9c5e-6a2f1b8c0d11\n",
            );
        // Each component of the release is in every host's store at each start, as its image's
        // are; none is placed by the test locket's own declaration.
        for name in RELEASE {
            builder = builder.component(name, wasm(name), &[]);
        }
        let hosts = builder.hosts();
        let nix = Nix::new(hosts.clone());
        builder = nix.programs(builder);
        let account = Arc::clone(&cloudflare);
        builder = builder.vendor("api.cloudflare.com", move |request| {
            let answer = account.lock().expect("the account").answer(&request);
            async move { answer }
        });
        for host in [
            "oauth2.googleapis.com",
            "compute.googleapis.com",
            "storage.googleapis.com",
        ] {
            let (project, hosts) = (Arc::clone(&google), hosts.clone());
            builder = builder.vendor(host, move |request| {
                let (project, hosts) = (Arc::clone(&project), hosts.clone());
                async move { made(&project, &hosts, &request).await }
            });
        }
        let directory = Arc::clone(&acme);
        builder = builder.vendor(ACME, move |request| {
            std::future::ready(Arc::clone(&directory).answer(&request))
        });
        let locket = Arc::new(builder.build().await);
        let directory = tempfile::tempdir().expect("a temporary directory");
        let directories = Directories {
            root: directory.path().join("reader/root"),
            state: directory.path().join("reader/state"),
        };
        let reader = locket.operator([], directories).await;
        let reader = reader.start().await.expect("the reader's kernel starts");
        let simulation = Simulation {
            locket,
            nix,
            cloudflare,
            acme,
            directory,
            reader,
            clock: Passing {
                paused: Paused::new(EPOCH),
                ahead: Arc::default(),
            },
            mail,
            ledger: Mutex::new(None),
            written: Mutex::default(),
        };
        simulation.release(https, http);
        simulation.files();
        for (host, platform) in [
            (MAC, "aarch64-darwin"),
            (GUEST, "aarch64-linux"),
            (CLOUD, "aarch64-linux"),
        ] {
            simulation
                .nix
                .machine(host, &path(&format!("image-{host}")));
            let system = path(&format!("system-{host}-1.drv"));
            simulation.evaluate(host, &system, platform);
        }
        simulation.app();
        simulation
    }

    /// Writes the release: each component of [`RELEASE`] as its source states it, but that
    /// `nix-cache` runs in the command alone and the edge listens on `https` and `http`, orders
    /// certificates from the ACME directory's stand-in, and is granted to reach it.
    fn release(&self, https: u16, http: u16) {
        for name in RELEASE {
            let to = self.release_of().components.join(name);
            std::fs::create_dir_all(&to).expect("the component's directory");
            std::fs::copy(source(name).join("world.wit"), to.join("world.wit"))
                .expect("the world is copied");
            let mut stated = std::fs::read_to_string(source(name).join(manifest::Component::FILE))
                .expect("the component's file");
            if name == "nix-cache" {
                stated = stated.replace(
                    "runs = [\"nixos\", \"darwin\", \"command\"]",
                    "runs = [\"command\"]",
                );
            }
            if name == "reverse-proxy" {
                stated = stated
                    .replace("https = \"443\"", &format!("https = \"{https}\""))
                    .replace("http = \"80\"", &format!("http = \"{http}\""))
                    .replace("listen = [80, 443]", "listen = [\"http\", \"https\"]")
                    .replace(
                        "https://acme-v02.api.letsencrypt.org/directory",
                        &common::acme::url("directory"),
                    )
                    .replace("acme-v02.api.letsencrypt.org", ACME);
            }
            std::fs::write(to.join(manifest::Component::FILE), stated).expect("the file");
            copy(&source(name).join("deps"), &to.join("deps"));
            std::fs::copy(wasm(name), to.join(locket_cli::release::WASM)).expect("the WebAssembly");
        }
        let images = self.release_of().images;
        std::fs::create_dir_all(&images).expect("the images' directory");
        let image = images.join(manifest::image(schema::declaration::Platform::Aarch64Linux));
        std::fs::write(image, frame(&disk())).expect("the image");
    }

    /// Writes the fixture's files into the locket's directory, and seals its sealed files.
    fn files(&self) {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/simulation/files");
        copy(&fixture, &self.files_of());
        {
            let directory = "nix/store";
            std::fs::create_dir_all(self.root().join(directory)).expect("the directory");
        }
        let account = json!({
            "type": "service_account",
            "client_email": format!("locket@{PROJECT}.iam.gserviceaccount.com"),
            "private_key": SERVICE_ACCOUNT_KEY,
            "token_uri": "https://oauth2.googleapis.com/token",
        });
        let sealed = [
            ("accounts/google-cloud/token.secret", account.to_string()),
            (
                "accounts/cloudflare/token.secret",
                "cloudflare-token".to_owned(),
            ),
            (
                "modules/mail/stalwart/secrets/resend-key.secret",
                "re_123".to_owned(),
            ),
        ];
        for (file, value) in sealed {
            let file: SecretFile = file.parse().expect("a sealed file");
            files::seal(&self.key(), &self.files_of(), &file, value.as_bytes()).expect("sealed");
        }
    }

    /// Makes `hosts` the store hosts, in the order `locket.toml` states its hosts.
    fn stores(&self, hosts: &[&str]) {
        let file = self.files_of().join("locket.toml");
        let text = std::fs::read_to_string(&file).expect("locket.toml");
        let mut stated = text.replace("roles = [\"store\", \"edge\"]", "roles = [\"edge\"]");
        for host in hosts {
            let header = format!("[hosts.{host}]\n");
            let at = stated.find(&header).expect("the host's table") + header.len();
            let rest = &stated[at..];
            let roles = rest.find("roles = [").expect("the host's roles") + at + "roles = [".len();
            stated.insert_str(roles, "\"store\", ");
        }
        std::fs::write(file, stated).expect("locket.toml");
    }

    /// Has nix evaluate `host` to the system `system` of `platform`; the cloud machine serves the
    /// mail server's name on its public ports and reads its sealed file.
    fn evaluate(&self, host: &str, system: &str, platform: &str) {
        let configuration = if host == CLOUD {
            let [smtp, imap] = self.mail;
            let network = json!({
                MAIL: {
                    "ports": { smtp.to_string(): 10025, imap.to_string(): 10993 },
                    "records": [{ "type": "MX", "value": "10 mail.example.org" }],
                },
            });
            configuration(system, platform, network, &["resend-key"])
        } else {
            configuration(system, platform, json!({}), &[])
        };
        self.nix.evaluate(host, configuration);
    }

    /// Has nix evaluate the app's flake: its source in the command's store, its world the
    /// fixture's `site`, its component the runtime's guest `web`.
    fn app(&self) {
        let source = path("source-site");
        let to = self.root().join(source.trim_start_matches('/'));
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/simulation/site");
        copy(&fixture, &to);
        let deps = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../locket/wit/deps");
        copy(&deps, &to.join("deps"));
        let wasm = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../runtime/guests/target/wasm32-wasip3/release/guest_web.wasm");
        let app = App {
            locked: format!("{FLAKE}/0c7ydlc"),
            source,
            derivation: path("site-component.drv"),
            wasm: std::fs::read(wasm).expect("the app's WebAssembly"),
        };
        self.nix.app(FLAKE, app);
    }

    /// Returns the command's root: a path a grant names is under it.
    fn root(&self) -> PathBuf {
        self.directory.path().join("root")
    }

    /// Returns the locket's directory.
    fn files_of(&self) -> PathBuf {
        self.root().join("locket")
    }

    /// Returns the release.
    fn release_of(&self) -> Release {
        Release {
            components: self.directory.path().join("release"),
            images: self.root().join("images"),
        }
    }

    /// Returns the key: the test locket's root seed.
    fn key(&self) -> Seed<Root> {
        Seed::<Root>::from_words(&self.locket.root().words()).expect("a seed")
    }

    /// Returns the command, run on the Mac, its kernels' state in `state`.
    fn command(&self, state: &str) -> Command {
        self.command_in(self.files_of(), state)
    }

    /// Returns the command of the locket's files in `files`, run on the Mac, its kernels' state
    /// in `state`.
    fn command_in(&self, files: PathBuf, state: &str) -> Command {
        let test = Arc::clone(&self.locket);
        let programs = Programs::default();
        let nix = self.nix.clone();
        for program in ["nix", "sudo"] {
            let nix = nix.clone();
            programs.insert(program, move |command, _| nix.clone().mac(MAC, command));
        }
        Command {
            root: self.key(),
            directory: Within::Named(files),
            locket: None,
            release: self.release_of(),
            directories: Directories {
                root: self.root(),
                state: self.directory.path().join(state),
            },
            operator: Box::new(move |_, _, _, components, directories| {
                async move { Ok(test.operator(components, directories).await) }.boxed()
            }),
            machine: Machine {
                name: MAC.to_owned(),
                system: "aarch64-darwin".to_owned(),
                proc: Arc::new(programs),
            },
            clock: Arc::new(self.clock.clone()),
        }
    }

    /// Runs `deploy --yes` from the state directory `state`, and returns how it ended and what
    /// it wrote, without colour.
    async fn deploy(&self, state: &str) -> (Exit, String) {
        let (exit, out) = self.run(self.command(state)).await;
        (exit.expect("the deploy runs"), out)
    }

    /// Runs `deploy --yes` of `command`, and returns how it ended, a refusal among them, and what
    /// it wrote, without colour.
    async fn run(&self, command: Command) -> (anyhow::Result<Exit>, String) {
        let options = Options {
            diff: false,
            yes: true,
        };
        let mut out = Written::default();
        *self.written.lock().expect("the output") = out.clone();
        let exit = self
            .waited("the deploy", command.deploy(options, &mut out))
            .await;
        let out = out.text();
        println!("{out}");
        (exit, out)
    }

    /// Waits until `holds` is true of what nix in memory holds, naming `what` it waits for.
    async fn until(&self, what: &str, holds: impl Fn(&Nix) -> bool) {
        self.waited(what, async {
            while !holds(&self.nix) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
    }

    /// Passes `span` on the command's clock at once: quiet the command waits through.
    fn pass(&self, span: Duration) {
        *self.clock.ahead.lock().expect("the clock") += span;
    }

    /// Passes the command's quiet, [`QUIET`], once `what` holds of nix in memory: a deploy that
    /// waits on hosts that do not move ends unfinished.
    async fn quiet(&self, what: &str, holds: impl Fn(&Nix) -> bool) {
        self.until(what, holds).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        self.pass(QUIET + Duration::from_secs(1));
    }

    /// Returns the endpoint ids of `a` and `b`, as the network names them.
    fn ids(&self, a: &str, b: &str) -> (identity::EndpointId, identity::EndpointId) {
        (self.locket.hosts().id(a), self.locket.hosts().id(b))
    }

    /// Runs `locket status` from the state directory `state`, and returns how it ended and what
    /// it wrote, without colour.
    async fn status(&self, state: &str) -> (Exit, String) {
        let shown = Shown {
            long: false,
            watch: false,
        };
        let mut out = Written::default();
        *self.written.lock().expect("the output") = out.clone();
        let exit = self
            .waited(
                "`locket status`",
                self.command(state).status(shown, &mut out),
            )
            .await;
        (exit.expect("the status runs"), out.text())
    }

    /// Awaits `future` for at most 60 seconds of tokio's time; where it runs out, panics naming
    /// `what` it waited for and where the simulation stood ([`Simulation::stood`]).
    async fn waited<T>(&self, what: impl Display, future: impl Future<Output = T>) -> T {
        match tokio::time::timeout(Duration::from_secs(60), future).await {
            Ok(output) => output,
            Err(_) => panic!("waited 60 s for {what}\n{}", self.stood().await),
        }
    }

    /// Returns where the simulation stands: what the command running wrote, and for each host
    /// whether its kernel runs, the serial it holds, and what `locket:status` and `locket:switch`
    /// last hold of it; then what `locket:run` last holds of each derivation.
    async fn stood(&self) -> String {
        let mut lines = vec![
            "the command wrote:".to_owned(),
            self.written.lock().expect("the output").text(),
        ];
        let log = Some(self.log());
        for host in [MAC, GUEST, CLOUD] {
            let kernel = self.locket.hosts().kernel(host);
            let serial = kernel
                .as_ref()
                .and_then(|kernel| kernel.declaration())
                .map(|held| held.serial);
            lines.push(format!(
                "{host}: runs {}, holds serial {serial:?}",
                kernel.is_some()
            ));
            let Some(log) = &log else { continue };
            let status = newest::<Status>(log, host).await;
            let switch = newest::<Switch>(log, host).await;
            lines.push(format!("  status: {status:?}"));
            lines.push(format!("  switch: {switch:?}"));
        }
        if let Some(log) = &log {
            let keys =
                tokio::time::timeout(Duration::from_secs(5), log.keys(&Run::TOPIC, None, 64)).await;
            match keys {
                Ok(Ok(keys)) => {
                    for key in keys {
                        let run = newest::<Run>(log, &key).await;
                        lines.push(format!("run {key}: {run:?}"));
                    }
                }
                read => lines.push(format!("runs not read: {read:?}")),
            }
        }
        lines.join("\n")
    }

    /// Starts the ledger, through the reader's kernel.
    fn ledger(&self) {
        let ledger = Ledger::start(Arc::clone(&self.locket), self.reader.clone());
        *self.ledger.lock().expect("the ledger") = Some(ledger);
    }

    /// Returns the log as the operator reads it, through the reader's kernel, handed the newest
    /// declaration a host holds.
    fn log(&self) -> log::Log {
        declared(&self.locket, &self.reader);
        self.reader.log().by(Principal::Operator)
    }

    /// Returns the newest declaration published, read again until there is one.
    async fn newest(&self) -> schema::declaration::Declaration {
        self.waited("the newest declaration", async {
            loop {
                if let Ok(Some(event)) = self.log().get(&Signed::TOPIC, "").await
                    && let Some(value) = event.value
                    && let Ok(signed) = schema::decode::<Signed>(&value)
                    && let Ok(declaration) = schema::decode(&signed.declaration)
                {
                    return declaration;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
    }

    /// Asserts what every scenario ends with: every host runs the newest declaration; `locket
    /// status` exits 0, showing `shown`; and every line the ledger appended and was acknowledged
    /// is in the log, once, in order.
    async fn converged(&self, shown: Expect) {
        let newest = self.newest().await;
        for host in newest.hosts.keys() {
            let runs = || async {
                let kernel = self.locket.hosts().kernel(host.as_str())?;
                let held = kernel.declaration()?;
                let running = kernel.status();
                let all = running
                    .components
                    .values()
                    .all(|state| *state == schema::kernel::State::Running);
                (held.serial == newest.serial && all).then_some(())
            };
            self.waited(format!("`{host}` to run serial {}", newest.serial), async {
                while runs().await.is_none() {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await;
        }
        let (exit, out) = self.status("status").await;
        assert_eq!(exit, Exit::Converged, "{out}");
        shown.assert_eq(&out);
        let ledger = self.ledger.lock().expect("the ledger").take();
        if let Some(ledger) = ledger {
            let acknowledged = ledger.acknowledged();
            let log = self.log();
            let events = self
                .waited(
                    "the ledger's events",
                    log.range(&Diagnostic::TOPIC, Offset::from(0), 1 << 20),
                )
                .await
                .expect("the log answers");
            let counts: Vec<u64> = events
                .iter()
                .filter_map(|event| schema::decode::<Diagnostic>(event.value.as_deref()?).ok())
                .filter(|line| line.component.as_str() == LEDGER)
                .filter_map(|line| line.line.parse().ok())
                .collect();
            let held: Vec<u64> = counts
                .iter()
                .copied()
                .filter(|count| acknowledged.contains(count))
                .collect();
            assert_eq!(
                held, acknowledged,
                "every acknowledged line is held once, in order"
            );
        }
    }
}

/// Answers `request` as Google's APIs do for `project`, and joins the host of each instance the
/// request makes, as the machine it is boots.
async fn made(
    project: &Mutex<Google>,
    hosts: &Hosts,
    request: &http::Request<Bytes>,
) -> http::Response<Bytes> {
    let (answer, new) = {
        let mut project = project.lock().expect("the project");
        let before: Vec<String> = project.instances.keys().cloned().collect();
        let answer = project.answer(request);
        let new: Vec<String> = project
            .instances
            .keys()
            .filter(|instance| !before.contains(instance))
            .cloned()
            .collect();
        (answer, new)
    };
    for instance in new {
        if let Some(host) = instance.strip_prefix("test-") {
            hosts.join(host).await;
        }
    }
    answer
}

/// Returns what `log` last holds of `key` on `E`'s topic, read within 5 seconds: the event's
/// value as `E`, or why there is none.
async fn newest<E: schema::Event + serde::de::DeserializeOwned + std::fmt::Debug>(
    log: &log::Log,
    key: &str,
) -> String {
    match tokio::time::timeout(Duration::from_secs(5), log.get(&E::TOPIC, key)).await {
        Ok(Ok(Some(event))) => match event.value.as_deref().map(schema::decode::<E>) {
            Some(Ok(value)) => format!("{value:?}"),
            Some(Err(error)) => format!("undecodable: {error}"),
            None => "removed".to_owned(),
        },
        Ok(Ok(None)) => "none".to_owned(),
        Ok(Err(error)) => format!("not read: {error}"),
        Err(_) => "not read in 5 s".to_owned(),
    }
}

/// Hands `kernel`, an operator's kernel of `locket`, the newest declaration a host of `locket`
/// holds, as the command hands its own the one the hosts keep.
fn declared(locket: &Locket, kernel: &kernel::Kernel) {
    let held = locket.hosts().running().into_iter().filter_map(|host| {
        let kernel = locket.hosts().kernel(host.as_str())?;
        kernel.declaration()
    });
    let newest = held.max_by_key(|declaration| declaration.serial);
    let newer = newest.filter(|newest| {
        kernel
            .declaration()
            .is_none_or(|kept| kept.serial < newest.serial)
    });
    if let Some(newest) = newer {
        drop(kernel.declare(locket.sign(&newest)));
    }
}

/// Returns the systems each host runs, by name.
fn systems(nix: &Nix) -> BTreeMap<String, String> {
    [MAC, GUEST, CLOUD]
        .map(|host| (host.to_owned(), nix.machine_of(host).current))
        .into()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_deploy_makes_the_cloud_machine_builds_and_switches_every_host_and_serves_the_name()
{
    each(|simulation| async move {
        simulation.ledger();
        let (exit, out) = simulation.deploy("state").await;
        assert_eq!(exit, Exit::Converged, "{out}");
        let declaration = simulation.newest().await;
        assert_eq!(declaration.serial, 2, "serial 1 handed, then the built one");
        for host in [MAC, GUEST, CLOUD] {
            let system = declaration.hosts[host].system.clone().expect("a system");
            assert_eq!(
                simulation.nix.machine_of(host).current,
                system.0,
                "`{host}` switched"
            );
        }
        let built: Vec<String> = simulation
            .nix
            .builds()
            .into_iter()
            .map(|(_, drv)| drv)
            .collect();
        assert!(built.contains(&path("site-component.drv")), "{built:?}");
        let records = simulation
            .cloudflare
            .lock()
            .expect("the account")
            .records
            .clone();
        let pointed = records
            .iter()
            .any(|record| record["name"] == SITE && record["content"] == ADDRESS);
        assert!(pointed, "{records:?}");
        let log = simulation.log();
        let key = certificate::Key {
            host: name(CLOUD),
            name: SITE.to_owned(),
        }
        .to_string();
        let certificate = simulation
            .waited("the name's certificate", async {
                loop {
                    if let Ok(Some(event)) = log.get(&Certificate::TOPIC, &key).await
                        && let Some(value) = event.value
                        && let Ok(held) = schema::decode::<Certificate>(&value)
                        && held.chain.is_some()
                    {
                        return held;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await;
        assert_eq!(certificate.name, SITE);
        assert!(!simulation.acme.issued().is_empty());
        simulation.converged(expect![[r#"
            ✓ cloud: 1.0.0, serial 2, 9 of 9 components running, system /nix/store/ackw47y0j2nhzkdl49lsa5n7ga3bqicm-system-cloud-1-built
            ✓ guest: 1.0.0, serial 2, 8 of 8 components running, system /nix/store/kb1jz7i2pdrr4h2pwrx07lhyp85k9z8b-system-guest-1-built
            ✓ mac: 1.0.0, serial 2, 8 of 8 components running, system /nix/store/dg9hga6hmj3kxc0idkpa7s3f03gk8awg-system-mac-1-built
        "#]]).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deploy_that_changes_one_host_s_module_switches_that_host_alone() {
    each(|simulation| async move {
        let (exit, out) = simulation.deploy("state").await;
        assert_eq!(exit, Exit::Converged, "{out}");
        simulation.ledger();
        let before = systems(&simulation.nix);
        simulation.evaluate(GUEST, &path("system-guest-2.drv"), "aarch64-linux");
        let (exit, out) = simulation.deploy("state").await;
        assert_eq!(exit, Exit::Converged, "{out}");
        let after = systems(&simulation.nix);
        assert_eq!(after[GUEST], output(&path("system-guest-2.drv")));
        for host in [MAC, CLOUD] {
            assert_eq!(after[host], before[host], "`{host}` did not switch");
        }
        simulation.converged(expect![[r#"
            ✓ cloud: 1.0.0, serial 3, 9 of 9 components running, system /nix/store/ackw47y0j2nhzkdl49lsa5n7ga3bqicm-system-cloud-1-built
            ✓ guest: 1.0.0, serial 3, 8 of 8 components running, system /nix/store/67ym1aiabra09p5liv9dky0a10rhr5hc-system-guest-2-built
            ✓ mac: 1.0.0, serial 3, 8 of 8 components running, system /nix/store/dg9hga6hmj3kxc0idkpa7s3f03gk8awg-system-mac-1-built
        "#]]).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deploy_with_a_host_stopped_is_unfinished_and_the_host_started_converges_with_no_command()
{
    each(|simulation| async move {
        let (exit, out) = simulation.deploy("state").await;
        assert_eq!(exit, Exit::Converged, "{out}");
        simulation.ledger();
        assert!(simulation.locket.stop(MAC).await, "the Mac ran");
        simulation.evaluate(CLOUD, &path("system-cloud-2.drv"), "aarch64-linux");
        let cloud = output(&path("system-cloud-2.drv"));
        let quiet = simulation.quiet("the cloud's switch", |nix| {
            nix.machine_of(CLOUD).current == cloud
        });
        let ((exit, out), ()) = tokio::join!(simulation.run(simulation.command("state")), quiet);
        assert_eq!(exit.expect("the deploy runs"), Exit::Unfinished, "{out}");
        assert_eq!(simulation.nix.machine_of(CLOUD).current, cloud);
        let declaration = simulation.newest().await;
        simulation.locket.start(MAC).await;
        simulation
            .waited(
                "the Mac to run the newest declaration with no command run",
                async {
                    loop {
                        let held = simulation
                            .locket
                            .hosts()
                            .kernel(MAC)
                            .and_then(|mac| mac.declaration());
                        if held.is_some_and(|held| held.serial == declaration.serial) {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                },
            )
            .await;
        simulation.converged(expect![[r#"
            ✓ cloud: 1.0.0, serial 3, 9 of 9 components running, system /nix/store/z43vd698jxjr04j0lf1fd1fawi30lrkz-system-cloud-2-built
            ✓ guest: 1.0.0, serial 3, 8 of 8 components running, system /nix/store/kb1jz7i2pdrr4h2pwrx07lhyp85k9z8b-system-guest-1-built
            ✓ mac: 1.0.0, serial 3, 8 of 8 components running, system /nix/store/dg9hga6hmj3kxc0idkpa7s3f03gk8awg-system-mac-1-built
        "#]]).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_store_host_restarted_during_a_deploy_loses_nothing_acknowledged_and_the_deploy_converges_or_is_unfinished_and_converges_next()
 {
    each(|simulation| async move {
        let (exit, out) = simulation.deploy("state").await;
        assert_eq!(exit, Exit::Converged, "{out}");
        simulation.ledger();
        simulation.evaluate(GUEST, &path("system-guest-2.drv"), "aarch64-linux");
        let pause = Duration::from_millis(200 + simulation.locket.seed() % 800);
        let restart = async {
            tokio::time::sleep(pause).await;
            assert!(simulation.locket.stop(CLOUD).await, "the store host ran");
            tokio::time::sleep(Duration::from_secs(2)).await;
            simulation.locket.start(CLOUD).await;
        };
        let ((exit, out), ()) = tokio::join!(simulation.run(simulation.command("state")), restart);
        match exit.expect("the deploy runs") {
            Exit::Converged => {}
            Exit::Unfinished => {
                let (exit, out) = simulation.deploy("state").await;
                assert_eq!(exit, Exit::Converged, "the next deploy converges: {out}");
            }
            exit => panic!("the deploy ended {exit:?}: {out}"),
        }
        simulation.converged(expect![[r#"
            ✓ cloud: 1.0.0, serial 3, 9 of 9 components running, system /nix/store/ackw47y0j2nhzkdl49lsa5n7ga3bqicm-system-cloud-1-built
            ✓ guest: 1.0.0, serial 3, 8 of 8 components running, system /nix/store/67ym1aiabra09p5liv9dky0a10rhr5hc-system-guest-2-built
            ✓ mac: 1.0.0, serial 3, 8 of 8 components running, system /nix/store/dg9hga6hmj3kxc0idkpa7s3f03gk8awg-system-mac-1-built
        "#]]).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_partitioned_from_the_store_host_keeps_running_what_it_ran_reverts_a_switch_it_cannot_confirm_holds_the_newest_declaration_healed_and_the_next_change_of_its_system_converges_it()
 {
    each(|simulation| async move {
        let (exit, out) = simulation.deploy("state").await;
        assert_eq!(exit, Exit::Converged, "{out}");
        simulation.ledger();
        let before = simulation.nix.machine_of(GUEST).current;
        let next = output(&path("system-guest-2.drv"));
        simulation.evaluate(GUEST, &path("system-guest-2.drv"), "aarch64-linux");
        let (guest, cloud) = simulation.ids(GUEST, CLOUD);
        simulation.nix.hold_switch(GUEST);
        let partitioned = async {
            simulation
                .until("the guest's activation to begin", |nix| {
                    nix.machine_of(GUEST).activating.as_deref() == Some(next.as_str())
                })
                .await;
            simulation.locket.network().partition(guest, cloud);
            simulation.nix.finish(GUEST);
            tokio::time::sleep(Duration::from_secs(2)).await;
            let kernel = simulation.locket.host(GUEST);
            let running = kernel
                .status()
                .components
                .values()
                .all(|state| *state == schema::kernel::State::Running);
            assert!(running, "the guest runs what it ran: {:?}", kernel.status());
            simulation.nix.elapse(GUEST);
            assert_eq!(
                simulation.nix.machine_of(GUEST).current,
                before,
                "the switch it could not confirm reverted"
            );
            simulation.locket.network().heal(guest, cloud);
            tokio::time::sleep(Duration::from_secs(1)).await;
            simulation.pass(QUIET + Duration::from_secs(1));
        };
        let ((exit, out), ()) =
            tokio::join!(simulation.run(simulation.command("state")), partitioned);
        // The switch the guest could not confirm reverted, which the deploy shows as failed.
        match exit.expect("the deploy runs") {
            Exit::Unfinished | Exit::Failed => {}
            exit => panic!("the deploy ended {exit:?}: {out}"),
        }
        let newest = simulation.newest().await;
        let held = simulation.locket.host(GUEST).declaration();
        assert_eq!(
            held.map(|held| held.serial),
            Some(newest.serial),
            "healed, the guest holds the newest declaration"
        );
        assert_eq!(
            simulation.nix.machine_of(GUEST).current,
            before,
            "healed, the guest runs its old system"
        );
        let changed = output(&path("system-guest-3.drv"));
        simulation.evaluate(GUEST, &path("system-guest-3.drv"), "aarch64-linux");
        let (exit, out) = simulation.deploy("state").await;
        assert_eq!(exit, Exit::Converged, "the next change converges it: {out}");
        assert_eq!(simulation.nix.machine_of(GUEST).current, changed);
        simulation.converged(expect![[r#"
            ✓ cloud: 1.0.0, serial 4, 9 of 9 components running, system /nix/store/ackw47y0j2nhzkdl49lsa5n7ga3bqicm-system-cloud-1-built
            ✓ guest: 1.0.0, serial 4, 8 of 8 components running, system /nix/store/xlqp5ywj97pnjl4b7jir6r80c2hrpnfg-system-guest-3-built
            ✓ mac: 1.0.0, serial 4, 8 of 8 components running, system /nix/store/dg9hga6hmj3kxc0idkpa7s3f03gk8awg-system-mac-1-built
        "#]]).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_builder_lost_while_it_builds_is_made_again_and_builds_and_the_derivation_is_built_once()
{
    each(|simulation| async move {
        let (exit, out) = simulation.deploy("state").await;
        assert_eq!(exit, Exit::Converged, "{out}");
        simulation.ledger();
        let derivation = path("system-guest-2.drv");
        simulation.evaluate(GUEST, &derivation, "aarch64-linux");
        simulation.nix.hold();
        let lost = async {
            simulation
                .until("the guest to build", |nix| {
                    nix.builds()
                        .iter()
                        .any(|(host, built)| host == GUEST && *built == derivation)
                })
                .await;
            simulation.locket.lose(GUEST).await;
            simulation.nix.machine(GUEST, &path("image-guest"));
            simulation.nix.release(true);
            // The deploy waits on a build whose builder is gone: its quiet passes.
            tokio::time::sleep(Duration::from_secs(1)).await;
            simulation.pass(QUIET + Duration::from_secs(1));
        };
        let ((exit, out), ()) = tokio::join!(simulation.run(simulation.command("state")), lost);
        // The deploy under way may converge, wait, or end with the build the lost machine
        // failed; the next hands the machine made again the declaration, and it builds.
        match exit.expect("the deploy runs") {
            Exit::Converged | Exit::Unfinished | Exit::Failed => {}
            exit => panic!("the deploy ended {exit:?}: {out}"),
        }
        let (exit, out) = simulation.deploy("state").await;
        assert_eq!(exit, Exit::Converged, "the next deploy converges: {out}");
        let completed = simulation.nix.completed();
        let once = completed
            .iter()
            .filter(|(_, built)| *built == derivation)
            .count();
        assert_eq!(once, 1, "built once: {completed:?}");
        simulation.converged(expect![[r#"
            ✓ cloud: 1.0.0, serial 3, 9 of 9 components running, system /nix/store/ackw47y0j2nhzkdl49lsa5n7ga3bqicm-system-cloud-1-built
            ✓ guest: 1.0.0, serial 3, 8 of 8 components running, system /nix/store/67ym1aiabra09p5liv9dky0a10rhr5hc-system-guest-2-built
            ✓ mac: 1.0.0, serial 3, 8 of 8 components running, system /nix/store/dg9hga6hmj3kxc0idkpa7s3f03gk8awg-system-mac-1-built
        "#]]).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_cloud_machine_made_again_keeps_its_address_and_its_name_s_certificate_is_not_ordered_again()
 {
    each(|simulation| async move {
        simulation.stores(&[MAC, GUEST, CLOUD]);
        let (exit, out) = simulation.deploy("state").await;
        assert_eq!(exit, Exit::Converged, "{out}");
        let issued = simulation.acme.issued().len();
        let records = simulation
            .cloudflare
            .lock()
            .expect("the account")
            .records
            .clone();
        simulation.locket.lose(CLOUD).await;
        simulation.nix.machine(CLOUD, &path("image-cloud"));
        simulation.ledger();
        let (exit, out) = simulation.deploy("state").await;
        assert_eq!(exit, Exit::Converged, "{out}");
        let after = simulation
            .cloudflare
            .lock()
            .expect("the account")
            .records
            .clone();
        assert_eq!(after, records, "the name points at the same address");
        assert_eq!(
            simulation.acme.issued().len(),
            issued,
            "no certificate is ordered again"
        );
        simulation.converged(expect![[r#"
            ✓ cloud: 1.0.0, serial 2, 9 of 9 components running, system /nix/store/ackw47y0j2nhzkdl49lsa5n7ga3bqicm-system-cloud-1-built
            ✓ guest: 1.0.0, serial 2, 8 of 8 components running, system /nix/store/kb1jz7i2pdrr4h2pwrx07lhyp85k9z8b-system-guest-1-built
            ✓ mac: 1.0.0, serial 2, 8 of 8 components running, system /nix/store/dg9hga6hmj3kxc0idkpa7s3f03gk8awg-system-mac-1-built
        "#]]).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn with_three_store_hosts_one_lost_then_the_leader_stopped_a_new_leader_acknowledges_throughout_and_the_lost_host_rejoins_holding_every_event()
 {
    each(|simulation| async move {
        simulation.stores(&[MAC, GUEST, CLOUD]);
        let (exit, out) = simulation.deploy("state").await;
        assert_eq!(exit, Exit::Converged, "{out}");
        simulation.ledger();
        tokio::time::sleep(Duration::from_secs(1)).await;
        simulation.locket.lose(GUEST).await;
        simulation.nix.machine(GUEST, &path("image-guest"));
        // The next deploy hands the machine made again the declaration; it signs nothing new.
        let (exit, out) = simulation.deploy("state").await;
        assert_eq!(exit, Exit::Converged, "{out}");
        let newest = simulation.newest().await;
        simulation
            .waited(
                "the lost host to rejoin with the newest declaration",
                async {
                    loop {
                        let held = simulation
                            .locket
                            .hosts()
                            .kernel(GUEST)
                            .and_then(|guest| guest.declaration());
                        if held.is_some_and(|held| held.serial == newest.serial) {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                },
            )
            .await;
        simulation
            .waited("the lost host's empty store to join as a voter", async {
                while !simulation.locket.log(GUEST).votes() {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await;
        assert!(simulation.locket.stop(MAC).await, "the leader ran");
        let acknowledged = || {
            let ledger = simulation.ledger.lock().expect("the ledger");
            ledger
                .as_ref()
                .map_or(0, |ledger| ledger.acknowledged().len())
        };
        let before = acknowledged();
        simulation
            .waited("an append acknowledged with the leader stopped", async {
                while acknowledged() <= before {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await;
        simulation.locket.start(MAC).await;
        simulation.converged(expect![[r#"
            ✓ cloud: 1.0.0, serial 2, 9 of 9 components running, system /nix/store/ackw47y0j2nhzkdl49lsa5n7ga3bqicm-system-cloud-1-built
            ✓ guest: 1.0.0, serial 2, 8 of 8 components running, system /nix/store/kb1jz7i2pdrr4h2pwrx07lhyp85k9z8b-system-guest-1-built
            ✓ mac: 1.0.0, serial 2, 8 of 8 components running, system /nix/store/dg9hga6hmj3kxc0idkpa7s3f03gk8awg-system-mac-1-built
        "#]]).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deploy_from_a_second_machine_while_the_first_waits_on_a_build_is_refused_or_publishes_and_the_hosts_run_one_declaration()
 {
    each(|simulation| async move {
        let (exit, out) = simulation.deploy("state").await;
        assert_eq!(exit, Exit::Converged, "{out}");
        simulation.ledger();
        let derivation = path("system-guest-2.drv");
        simulation.evaluate(GUEST, &derivation, "aarch64-linux");
        simulation.nix.hold();
        let first = simulation.run(simulation.command("first"));
        let second = async {
            simulation
                .until("the first deploy's build", |nix| {
                    nix.builds().iter().any(|(_, built)| *built == derivation)
                })
                .await;
            let mut out = Written::default();
            let options = Options {
                diff: false,
                yes: true,
            };
            let second = simulation.command("second").deploy(options, &mut out);
            let released = async {
                tokio::time::sleep(Duration::from_secs(1)).await;
                simulation.nix.release(false);
            };
            let (exit, ()) = tokio::join!(second, released);
            (exit, out.text())
        };
        let ((first, first_out), (second, second_out)) = tokio::join!(first, second);
        let ended = [&first, &second].map(|exit| match exit {
            Ok(Exit::Converged) => "converged",
            Err(error) if matches!(error.downcast_ref(), Some(locket_cli::Refusal::Superseded)) => {
                "superseded"
            }
            Ok(exit) => panic!("a deploy ended {exit:?}: {first_out}\n{second_out}"),
            Err(error) => panic!("a deploy failed: {error:#}: {first_out}\n{second_out}"),
        });
        let mut ended = ended.to_vec();
        ended.sort_unstable();
        assert_eq!(
            ended,
            ["converged", "superseded"],
            "{first_out}\n{second_out}"
        );
        simulation.converged(expect![[r#"
            ✓ cloud: 1.0.0, serial 3, 9 of 9 components running, system /nix/store/ackw47y0j2nhzkdl49lsa5n7ga3bqicm-system-cloud-1-built
            ✓ guest: 1.0.0, serial 3, 8 of 8 components running, system /nix/store/67ym1aiabra09p5liv9dky0a10rhr5hc-system-guest-2-built
            ✓ mac: 1.0.0, serial 3, 8 of 8 components running, system /nix/store/dg9hga6hmj3kxc0idkpa7s3f03gk8awg-system-mac-1-built
        "#]]).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_locket_moved_with_its_key_and_files_to_a_new_directory_and_state_deploys_and_changes_nothing()
 {
    each(|simulation| async move {
        let (exit, out) = simulation.deploy("state").await;
        assert_eq!(exit, Exit::Converged, "{out}");
        let declared = simulation.newest().await;
        let moved = simulation.root().join("moved");
        copy(&simulation.files_of(), &moved);
        simulation.ledger();
        let (exit, out) = simulation
            .run(simulation.command_in(moved, "moved-state"))
            .await;
        assert_eq!(exit.expect("the deploy runs"), Exit::Converged, "{out}");
        let changed: Vec<&str> = out
            .lines()
            .filter(|line| {
                ["+ ", "~ ", "- "]
                    .iter()
                    .any(|mark| line.trim_start().starts_with(mark))
            })
            .collect();
        assert!(
            changed.is_empty(),
            "the deploy changes nothing: {changed:?}"
        );
        assert_eq!(
            simulation.newest().await.serial,
            declared.serial,
            "no declaration is signed again"
        );
        simulation.converged(expect![[r#"
            ✓ cloud: 1.0.0, serial 2, 9 of 9 components running, system /nix/store/ackw47y0j2nhzkdl49lsa5n7ga3bqicm-system-cloud-1-built
            ✓ guest: 1.0.0, serial 2, 8 of 8 components running, system /nix/store/kb1jz7i2pdrr4h2pwrx07lhyp85k9z8b-system-guest-1-built
            ✓ mac: 1.0.0, serial 2, 8 of 8 components running, system /nix/store/dg9hga6hmj3kxc0idkpa7s3f03gk8awg-system-mac-1-built
        "#]]).await;
    })
    .await;
}
