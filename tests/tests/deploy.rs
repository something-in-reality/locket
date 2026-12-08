//! `deploy` on the test locket, each test named as the rule it states.
//!
//! One host, `exeter`, the store host, runs `log`, `blob`, `deploy` and the test's own component,
//! which imports `locket:deploy/deploy` as the command does. `deploy` reads the locket's files
//! from [`LOCKET`], and the directories nix names from the host's store, where the test writes a
//! copy of this tree's components. It runs against the test locket's stand-in program `nix`,
//! which answers each evaluation as nix's would, and hands each `nix copy` to the real `nix` of the
//! dev shell, its store a directory of its own, publishing to the real `nix-cache` on a free port
//! of loopback. Each component is declared with the memory and grants its `component.toml`
//! states; the components are built first, by `nix/gate`, and read from
//! `target/wasm32-wasip3/release`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::future::Future;
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use kernel::proc::Command;
use kernel::test::{Locket, Output};
use kernel::{Message, Native};
use locket::declaration::{Declaration, Platform, Setting, Use, World};
use locket::deploy::{Component, Evaluated, Host, Requirements};
use locket::interface::DEPLOY;
use locket::nix::{Derivation, Narinfo, StorePath};
use locket::provider::Ports;
use locket::setting::DIRECTORY;
use locket::{Error, Event as _, Principal, native};
use locket::{Name, Topic};
use log::Offset;
use nix_store::cache::PORT;
use nix_store::proc::nix;
use serde::Serialize;
use serde::de::DeserializeOwned;
use wit_parser::{Resolve, WorldItem, WorldKey};

/// The host: the store host, and the one `deploy` runs on.
const HOST: &str = "exeter";

/// The test's own component, which sends `deploy` its requests.
const TEST: &str = "test";

/// The component under test.
const DEPLOY_COMPONENT: &str = "deploy";

/// The cache's component.
const CACHE: &str = "nix-cache";

/// The locket's directory, which `deploy`'s grant reads.
const LOCKET: &str = "/locket";

/// The locket's `locket.toml`: a Linux host with modules, which builds, and a Mac with none.
const LOCKET_TOML: &str = r#"
name = "home"
stores = ["exeter"]

[hosts.exeter]
platform = "x86_64-linux"
modules = ["base"]

[hosts.laptop]
platform = "aarch64-darwin"

[components.nix]
hosts = ["exeter"]

[components.nix-cache]
hosts = ["exeter", "laptop"]
"#;

/// The components `locket.toml` places, each from this tree's `components/`.
const PLACED: [&str; 2] = ["nix", "nix-cache"];

/// The directory of the store that holds the release's source, as nix names it.
const SOURCE: &str = "/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-source";

/// The derivation of `exeter`'s system, as the stand-in prints it.
const SYSTEM: &str = "/nix/store/1c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-nixos-system-exeter.drv";

/// The derivations the tests copy with the real nix: `c` refers to `b` and `b` to `a`.
const CLOSURE: &str = r#"
let
  link = name: text: derivation {
    inherit name;
    system = builtins.currentSystem;
    builder = "/bin/sh";
    args = [ "-c" "echo ${text} > $out" ];
  };
in rec {
  a = link "a" "a";
  b = link "b" "${a}";
  c = link "c" "${b}";
}
"#;

/// The test's own component: it sends `deploy` its requests, as the command does.
struct Probe;

impl Native for Probe {
    fn name(&self) -> &str {
        TEST
    }

    fn handle(&self, _: Principal, _: Message) -> BoxFuture<'static, locket::Result<Message>> {
        Box::pin(async { Err(Error::Reject("the test exports nothing".into())) })
    }

    fn apply(&self, _: Arc<Declaration>) {}
}

/// Returns the directory of the component `name`.
fn source(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../components")
        .join(name)
}

/// Returns the file of the built component `name`.
fn wasm(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../target/wasm32-wasip3/release")
        .join(format!("{}.wasm", name.replace('-', "_")))
}

/// Returns the text of the `component.toml` of the component `name`.
fn component_toml(name: &str) -> String {
    let path = source(name).join(manifest::Requirements::FILE);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("`{}` does not read: {error}", path.display()))
}

/// Returns what the `component.toml` of the component `name` states.
fn requirements(name: &str) -> manifest::Requirements {
    component_toml(name)
        .parse::<manifest::Requirements>()
        .unwrap_or_else(|error| panic!("`{name}`: {error}"))
}

/// Returns a port of loopback no socket holds now.
fn free() -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a free port");
    listener.local_addr().expect("a bound address").port()
}

/// Returns the milliseconds since the Unix epoch.
fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}

/// Returns `name` as a topic.
fn named(name: &str) -> Topic {
    name.parse().expect("the contract's topics are topics")
}

/// Awaits `future`, failing past `seconds`.
async fn within<T>(seconds: u64, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(seconds), future)
        .await
        .expect("in time")
}

/// Returns what `attempt` returns once it is `Ok`, trying again for a minute.
async fn until<T, E: Debug, F: Future<Output = Result<T, E>>>(mut attempt: impl FnMut() -> F) -> T {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        match attempt().await {
            Ok(value) => return value,
            Err(error) => assert!(
                tokio::time::Instant::now() < deadline,
                "still failing: {error:?}"
            ),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Copies the directory `from` to `to`, each link followed.
fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("the directory is created");
    for entry in std::fs::read_dir(from).expect("the directory reads") {
        let path = entry.expect("an entry").path();
        let target = to.join(path.file_name().expect("a name"));
        if path.is_dir() {
            copy(&path, &target);
        } else {
            std::fs::copy(&path, &target).expect("the file is copied");
        }
    }
}

/// Returns the directory nix names of the placed component `name`.
fn directory(name: &str) -> String {
    format!("{SOURCE}/components/{name}")
}

/// Returns the derivation the stand-in prints of the placed component `name`.
fn derivation(name: &str) -> String {
    format!("/nix/store/2c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-{name}.drv")
}

/// How a run of the real nix ended.
#[derive(Debug)]
struct Ran {
    success: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    status: i32,
}

/// The real nix: its configuration, caches, store and temporary files in a directory of its own.
#[derive(Debug)]
struct Nix {
    directory: tempfile::TempDir,
}

impl Nix {
    /// Returns a nix with an empty store, and a `nix.conf` that names no substituter.
    fn new() -> Nix {
        let directory = tempfile::tempdir().expect("a directory");
        for name in [
            "conf", "home", "cache", "config", "data", "state", "tmp", "store",
        ] {
            std::fs::create_dir(directory.path().join(name)).expect("a directory");
        }
        std::fs::write(directory.path().join("conf/nix.conf"), "substituters =\n")
            .expect("nix.conf");
        std::fs::write(directory.path().join("closure.nix"), CLOSURE).expect("closure.nix");
        Nix { directory }
    }

    /// Returns the path `name` of its directory.
    fn path(&self, name: &str) -> String {
        self.directory.path().join(name).display().to_string()
    }

    /// Runs `nix` with `arguments` on its store, and prints it and how it ended.
    async fn run(&self, arguments: Vec<String>) -> Ran {
        let mut command = tokio::process::Command::new("nix");
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.path("home"))
            .env("NIX_CONF_DIR", self.path("conf"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("TMPDIR", self.path("tmp"))
            .args(&arguments)
            .args(["--store", &self.path("store")])
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let output = within(300, command.output()).await.expect("nix runs");
        println!(
            "$ nix {}\n{}\n{}{}",
            arguments.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ran {
            success: output.status.success(),
            stdout: output.stdout,
            stderr: output.stderr,
            status: output.status.code().unwrap_or(1),
        }
    }

    /// Instantiates `attribute` of `closure.nix` in its store, and returns its derivation's path.
    async fn instantiate(&self, attribute: &str) -> StorePath {
        let (file, installable) = (self.path("closure.nix"), format!("{attribute}.drvPath"));
        let arguments = [
            "eval",
            "--impure",
            "--raw",
            "--file",
            file.as_str(),
            installable.as_str(),
        ];
        let ran = self.run(nix(arguments.map(str::to_owned)).arguments).await;
        assert!(ran.success, "`{attribute}` instantiates");
        String::from_utf8_lossy(&ran.stdout)
            .trim()
            .parse()
            .expect("a store path")
    }
}

/// The test locket's stand-in `nix`: it records each command, answers each evaluation as nix's
/// would, or fails it as nix does, and hands each copy to the real nix.
#[derive(Debug, Clone, Default)]
struct StandIn {
    commands: Arc<Mutex<Vec<Vec<String>>>>,
}

/// What the stand-in prints of the function `components` of the locket's flake.
#[derive(Debug, Clone)]
enum Components {
    /// Each placed component, in [`SOURCE`].
    Placed,
    /// The directory named, for each placed component.
    At(String),
    /// nix's error, of which this is the message.
    Fails(String),
}

impl StandIn {
    /// Returns the program: it prints `components` of the function `components`, and hands each
    /// copy to `copier`.
    fn program(
        &self,
        components: Components,
        copier: Option<Arc<Nix>>,
    ) -> impl Fn(Command, Vec<u8>) -> BoxFuture<'static, Output> + Send + Sync + 'static {
        let commands = Arc::clone(&self.commands);
        move |command: Command, _| {
            let arguments = command.arguments;
            commands
                .lock()
                .expect("the commands")
                .push(arguments.clone());
            let applies = |function: &str| {
                arguments
                    .iter()
                    .any(|argument| argument.starts_with(&format!("locket: locket.{function} ")))
            };
            let printed = |json: serde_json::Value| Output {
                stdout: json.to_string().into(),
                ..Output::default()
            };
            let output = if applies("components") {
                match &components {
                    Components::Placed => {
                        printed(PLACED.iter().map(|&name| (name, directory(name))).collect())
                    }
                    Components::At(path) => {
                        printed(PLACED.iter().map(|&name| (name, path.clone())).collect())
                    }
                    Components::Fails(message) => {
                        let error =
                            serde_json::json!({ "action": "msg", "level": 0, "msg": message });
                        Output {
                            stderr: format!("@nix {error}").into(),
                            status: 1,
                            ..Output::default()
                        }
                    }
                }
            } else if applies("derivations") {
                printed(serde_json::json!({
                    "hosts": { "exeter": {
                        "system": SYSTEM,
                        "requirements": { "names": [], "records": [], "buckets": {}, "tcp": [22], "udp": [] },
                    } },
                    "components": PLACED.iter().map(|&name| (name, derivation(name))).collect::<serde_json::Value>(),
                }))
            } else {
                Output::default()
            };
            let copier = copier
                .clone()
                .filter(|_| arguments.iter().any(|argument| argument == "copy"));
            Box::pin(async move {
                match copier {
                    Some(copier) => {
                        let ran = copier.run(arguments).await;
                        Output {
                            stdout: ran.stdout,
                            stderr: ran.stderr,
                            status: ran.status,
                        }
                    }
                    None => output,
                }
            })
        }
    }

    /// Returns each command that applies the function `function`, or names the subcommand
    /// `function`.
    fn count(&self, function: &str) -> usize {
        let commands = self.commands.lock().expect("the commands");
        let named = |arguments: &&Vec<String>| {
            arguments.iter().any(|argument| {
                argument == function || argument.starts_with(&format!("locket: locket.{function} "))
            })
        };
        commands.iter().filter(named).count()
    }

    /// Returns the arguments of the first command that applies `function`.
    fn applied(&self, function: &str) -> Option<String> {
        let commands = self.commands.lock().expect("the commands");
        let prefix = format!("locket: locket.{function} ");
        commands
            .iter()
            .flatten()
            .find(|argument| argument.starts_with(&prefix))
            .cloned()
    }
}

/// A test locket running `deploy`, and `nix-cache` where a test copies.
struct Test {
    locket: Locket,
    log: log::native::Component,
    _directory: tempfile::TempDir,
}

/// Returns the running test locket with `deploy` against `program`, and `nix-cache` where
/// `cache`, each as its `component.toml` states, with the locket's files in [`LOCKET`] and the
/// placed components in the store.
async fn built<F>(program: F, cache: bool) -> Test
where
    F: Fn(Command, Vec<u8>) -> BoxFuture<'static, Output> + Send + Sync + 'static,
{
    let temporary = tempfile::tempdir().expect("a temporary directory");
    let log = log::native::Component::new(HOST, temporary.path().join(HOST), now);
    let (made, held) = (log.clone(), log.clone());
    let world = World {
        imports: vec![DEPLOY.into()],
        exports: Vec::new(),
    };
    let granted: BTreeMap<Topic, BTreeSet<Use>> = [Derivation::TOPIC, Narinfo::TOPIC]
        .into_iter()
        .map(|topic| (topic, BTreeSet::from([Use::Read])))
        .collect();
    let port = free();
    let mut builder = Locket::builder()
        .seed(17)
        .host(HOST)
        .stores(&[HOST])
        .native(&[HOST], native::log(), move |_: &str| made.clone())
        .native(&[HOST], native::blob(), move |host: &str| {
            blob::Component::new(host, held.log())
        })
        .native(&[HOST], world, |_: &str| Probe)
        .edit(TEST, |test| test.grants.topics = granted)
        .program("nix", program);
    let mut names = vec![DEPLOY_COMPONENT];
    if cache {
        names.push(CACHE);
    }
    for name in names {
        let requirements = requirements(name);
        for (topic, &keep) in &requirements.topics {
            builder = builder.topic(topic, keep);
        }
        let mut values = BTreeMap::from([(PORT.to_owned(), port.to_string())]);
        if name == DEPLOY_COMPONENT {
            values.insert(DIRECTORY.to_owned(), LOCKET.to_owned());
        }
        let grants = requirements
            .grants(&name.parse().expect("a name"), &values)
            .unwrap_or_else(|error| panic!("`{name}`: {error}"));
        builder = builder
            .component(name, wasm(name), &[HOST])
            .edit(name, move |component| {
                component.memory = requirements.memory;
                component.grants = grants;
                if !component.grants.sockets.loopback.is_empty() {
                    component.grants.sockets.loopback = vec![port];
                }
                component.settings = values
                    .into_iter()
                    .map(|(name, value)| (name, Setting::Value(value)))
                    .collect();
            });
    }
    let locket = builder.build().await;
    let root = locket.directories(HOST).root;
    let files = root.join(LOCKET.trim_start_matches('/'));
    std::fs::create_dir_all(&files).expect("the locket's directory is created");
    std::fs::write(files.join(manifest::Manifest::FILE), LOCKET_TOML)
        .expect("locket.toml is written");
    for name in PLACED {
        let placed = root.join(directory(name).trim_start_matches('/'));
        std::fs::create_dir_all(&placed).expect("the component's directory is created");
        for file in ["world.wit", manifest::Requirements::FILE] {
            std::fs::copy(source(name).join(file), placed.join(file)).expect("the file is copied");
        }
        copy(&source(name).join("deps"), &placed.join("deps"));
    }
    within(120, locket.running()).await;
    Test {
        locket,
        log,
        _directory: temporary,
    }
}

impl Test {
    /// Sends `deploy` the request `function` with `params`, and returns its answer.
    async fn ask<P: Serialize, R: DeserializeOwned>(
        &self,
        function: &str,
        params: &P,
    ) -> Result<R, Error> {
        let target = self
            .locket
            .host(HOST)
            .export(TEST, DEPLOY_COMPONENT, DEPLOY, None);
        let target = target.expect("the declaration states `deploy`");
        let response = within(600, target.call(function, Message::of(params))).await;
        let response = response.unwrap_or_else(|error| panic!("`deploy` does not answer: {error}"));
        locket::decode::<Result<R, Error>>(&response.bytes).expect("the answer decodes")
    }

    /// Returns what the locket's files evaluate to.
    async fn evaluate(&self) -> Result<Evaluated, Error> {
        self.ask("evaluate", &()).await
    }

    /// Has `deploy` copy and publish `derivations`.
    async fn build(&self, derivations: &[Derivation]) -> Result<(), Error> {
        self.ask("build", &(derivations,)).await
    }

    /// Returns every event of `topic`, in order.
    async fn events(&self, topic: &str) -> Vec<log::Event> {
        let (log, topic) = (self.log.log(), named(topic));
        until(|| log.range(TEST, &topic, Offset::from(0), 4096)).await
    }

    /// Returns whether `locket:narinfo@1` holds the narinfo of `path`.
    async fn cached(&self, path: &StorePath) -> bool {
        let (log, topic) = (self.log.log(), Narinfo::TOPIC);
        let event = until(|| log.get(TEST, &topic, path.hash_part())).await;
        event.is_some_and(|event| event.value.is_some())
    }
}

/// Returns the interfaces `world.wit` of the component `name` imports and exports, as
/// `wit-parser` resolves its directory.
fn world(name: &str) -> World {
    let mut resolve = Resolve::default();
    let (package, _) = resolve.push_dir(source(name)).expect("the world resolves");
    let world = resolve
        .select_world(&[package], None)
        .expect("the package states one world");
    let world = &resolve.worlds[world];
    let interface = |(key, item): (&WorldKey, &WorldItem)| {
        matches!(item, WorldItem::Interface { .. }).then(|| resolve.name_world_key(key))
    };
    World {
        imports: world.imports.iter().filter_map(interface).collect(),
        exports: world.exports.iter().filter_map(interface).collect(),
    }
}

/// Returns `evaluated` with each world's interfaces in order.
fn sorted(mut evaluated: Evaluated) -> Evaluated {
    for component in evaluated.components.values_mut() {
        component.world.imports.sort();
        component.world.exports.sort();
    }
    evaluated
}

#[tokio::test(flavor = "multi_thread")]
async fn a_locket_s_files_evaluate_to_each_host_s_system_and_requirements_and_each_component_s_world_and_requirements_and_a_component_of_the_release_has_no_derivation()
 {
    let stand_in = StandIn::default();
    let test = built(stand_in.program(Components::Placed, None), false).await;
    let evaluated = test.evaluate().await.expect("the files evaluate");
    let linux = |path: &str| Derivation {
        path: StorePath(path.into()),
        platform: Platform::X86_64Linux,
    };
    let required = Requirements {
        ports: Ports {
            tcp: vec![22],
            udp: Vec::new(),
        },
        ..Requirements::default()
    };
    let exeter = Host {
        system: linux(SYSTEM),
        requirements: required,
    };
    let component = |name: &str| Component {
        derivation: None,
        world: world(name),
        requirements: component_toml(name),
    };
    let expected = Evaluated {
        hosts: BTreeMap::from([(Name::from_static(HOST), exeter)]),
        components: PLACED
            .iter()
            .map(|&name| (Name::from_static(name), component(name)))
            .collect(),
    };
    assert_eq!(sorted(evaluated), sorted(expected));
    let applied = stand_in
        .applied("derivations")
        .expect("the derivations are evaluated");
    let listen = requirements(CACHE).grants.sockets.listen;
    let stated = format!(
        r#"\"listen\":{}"#,
        serde_json::to_string(&listen).expect("JSON")
    );
    assert!(applied.contains(&stated), "{applied}");
    assert_eq!(
        (stand_in.count("components"), stand_in.count("derivations")),
        (1, 1)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_nix_refuses_to_evaluate_is_rejected_with_nix_s_last_lines() {
    let stand_in = StandIn::default();
    let message = "error: undefined variable 'nixosSystem'";
    let test = built(
        stand_in.program(Components::Fails(message.into()), None),
        false,
    )
    .await;
    assert_eq!(test.evaluate().await, Err(Error::Reject(message.into())));
    assert_eq!(
        (stand_in.count("components"), stand_in.count("derivations")),
        (1, 0)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_directory_outside_the_store_is_never_read() {
    let stand_in = StandIn::default();
    let test = built(stand_in.program(Components::At(LOCKET.into()), None), false).await;
    assert!(matches!(test.evaluate().await, Err(Error::Reject(_))));
    let escaping = StandIn::default();
    let test = built(
        escaping.program(Components::At(format!("{SOURCE}/../../..{LOCKET}")), None),
        false,
    )
    .await;
    assert!(matches!(test.evaluate().await, Err(Error::Reject(_))));
    for stand_in in [stand_in, escaping] {
        assert_eq!(stand_in.count("derivations"), 0);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn build_copies_each_derivation_s_closure_to_the_cache_and_publishes_each_once() {
    let source = Arc::new(Nix::new());
    let (a, b, c) = (
        source.instantiate("a").await,
        source.instantiate("b").await,
        source.instantiate("c").await,
    );
    let stand_in = StandIn::default();
    let test = built(
        stand_in.program(Components::Placed, Some(Arc::clone(&source))),
        true,
    )
    .await;
    let linux = |path: &StorePath| Derivation {
        path: path.clone(),
        platform: Platform::X86_64Linux,
    };
    let derivations = [linux(&c), linux(&b)];
    until(|| test.build(&derivations)).await;
    for path in [&a, &b, &c] {
        assert!(test.cached(path).await, "the cache holds `{path}`");
    }
    let published = test.events(&Derivation::TOPIC).await;
    let keys: Vec<String> = published.iter().map(|event| event.key.clone()).collect();
    assert_eq!(keys.len(), 2, "{keys:?}");
    assert_eq!(
        BTreeSet::from_iter(keys),
        BTreeSet::from([b.to_string(), c.to_string()])
    );
    for event in &published {
        let value = event.value.as_deref().expect("a derivation");
        let derivation: Derivation = locket::decode(value).expect("a derivation event");
        assert!(derivations.contains(&derivation), "{derivation:?}");
    }
    assert_eq!(stand_in.count("copy"), 1);
    assert_eq!(test.build(&derivations).await, Ok(()));
    assert_eq!(test.events(&Derivation::TOPIC).await.len(), 2);
    assert_eq!(stand_in.count("copy"), 1);
}

/// Returns whether `interface` is of `wasi:cli`, `wasi:clocks` or `wasi:random`, at any version:
/// the kernel serves them to every component with no grant, and Rust's std imports them.
fn served(interface: &str) -> bool {
    ["wasi:cli/", "wasi:clocks/", "wasi:random/"]
        .iter()
        .any(|package| interface.starts_with(package))
}

#[tokio::test(flavor = "multi_thread")]
async fn the_built_component_imports_and_exports_exactly_what_its_world_wit_states() {
    let locket = Locket::builder()
        .host(HOST)
        .component(DEPLOY_COMPONENT, wasm(DEPLOY_COMPONENT), &[])
        .build()
        .await;
    let unserved = |interfaces: &[String]| -> BTreeSet<String> {
        interfaces
            .iter()
            .filter(|interface| !served(interface))
            .cloned()
            .collect()
    };
    let built = &locket.declaration().components[DEPLOY_COMPONENT].world;
    let stated = world(DEPLOY_COMPONENT);
    assert_eq!(
        (unserved(&built.imports), unserved(&built.exports)),
        (unserved(&stated.imports), unserved(&stated.exports))
    );
}
