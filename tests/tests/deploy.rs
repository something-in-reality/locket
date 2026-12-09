//! `deploy` on the test locket, each test named as the rule it states.
//!
//! `deploy` runs in the test locket's operator kernel, as it runs in the command's, with the
//! settings the command gives it: the locket's directory and the cache's port. One host,
//! `exeter`, is the store host. `deploy` runs against the test locket's stand-in program `nix`,
//! which prints each configuration as nix's would, or fails as nix does, and hands each
//! `nix copy` to the real `nix` of the dev shell, its store a directory of its own, publishing to
//! the real `nix-cache` on a free port of loopback in the same kernel. Each component is stated
//! with the memory and grants its `component.toml` states; the components are built first, by
//! `nix/gate`, and read from `target/wasm32-wasip3/release`.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use common::{free, name, requirements, source, until, wasm, within, worlds};
use futures::future::BoxFuture;
use kernel::Kernel;
use kernel::test::{Locket, Output};
use log::Offset;
use nix_store::cache::PORT;
use nix_store::proc::nix;
use runtime::Command;
use schema::blob::Object;
use schema::declaration::{Component, Setting, Source, World};
use schema::deploy::{Build, Derivation, Evaluate, Evaluated, Forward, Host, Network, Secrets};
use schema::nix::{Narinfo, StorePath};
use schema::provider::dns::{Kind, Record};
use schema::provider::machine::{Platform, Ports};
use schema::setting::DIRECTORY;
use schema::{Error, Event as _, Hash};
use serde_json::{Value, json};
use wit_parser::{Resolve, WorldItem, WorldKey};

/// The store host.
const HOST: &str = "exeter";

/// The component under test.
const DEPLOY: &str = "deploy";

/// The cache's component.
const CACHE: &str = "nix-cache";

/// The locket's directory, which `deploy`'s grant reads.
const LOCKET: &str = "/locket";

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

/// What the stand-in prints of `nixosConfigurations`.
#[derive(Debug, Clone)]
enum Configurations {
    /// The configurations, by name.
    Printed(Value),
    /// nix's error, of which this is the message.
    Fails(String),
}

/// The test locket's stand-in `nix`: it records each command, prints the configurations of the
/// locket's flake or fails as nix does, and hands each copy to the real nix.
#[derive(Debug, Clone, Default)]
struct StandIn {
    commands: Arc<Mutex<Vec<Vec<String>>>>,
}

impl StandIn {
    /// Returns the program: it prints `configurations` of `nixosConfigurations`, none of
    /// `darwinConfigurations`, and hands each copy to `copier`.
    fn program(
        &self,
        configurations: Configurations,
        copier: Option<Arc<Nix>>,
    ) -> impl Fn(Command, Vec<u8>) -> BoxFuture<'static, Output> + Send + Sync + 'static {
        let commands = Arc::clone(&self.commands);
        move |command: Command, _| {
            let arguments = command.arguments;
            commands
                .lock()
                .expect("the commands")
                .push(arguments.clone());
            let names = |output: &str| arguments.iter().any(|a| a.ends_with(&format!("#{output}")));
            let printed = |json: Value| Output {
                stdout: json.to_string().into(),
                ..Output::default()
            };
            let output = if names("nixosConfigurations") {
                match &configurations {
                    Configurations::Printed(json) => printed(json.clone()),
                    Configurations::Fails(message) => {
                        let error = json!({ "action": "msg", "level": 0, "msg": message });
                        Output {
                            stderr: format!("@nix {error}").into(),
                            status: 1,
                            ..Output::default()
                        }
                    }
                }
            } else if names("darwinConfigurations") {
                printed(json!({}))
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

    /// Returns how many commands name the subcommand `subcommand`.
    fn count(&self, subcommand: &str) -> usize {
        let commands = self.commands.lock().expect("the commands");
        let named = |arguments: &&Vec<String>| arguments.iter().any(|a| a == subcommand);
        commands.iter().filter(named).count()
    }
}

/// Returns `exeter`'s configuration as nix prints it: its system, a name it serves with a record,
/// the ports its firewall admits, and the sealed files it reads.
fn exeter() -> Value {
    json!({
        "exeter": {
            "system": SYSTEM,
            "platform": "x86_64-linux",
            "requirements": {
                "network": {
                    "mail.example.org": {
                        "ports": { "25": 2525 },
                        "records": [{ "type": "MX", "value": "10 mail.example.org" }],
                    },
                },
                "firewall": { "tcp": [80, 443], "udp": [7842] },
                "secrets": { "services": ["resend-key"], "users": { "dyl": ["netrc"] } },
            },
        },
    })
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

/// Returns the component `name` as the command states it in its kernel: its blob, its world,
/// and the memory and grants its `component.toml` states, with its settings and `given`.
fn stated(name: &str, given: &BTreeMap<String, String>) -> Component {
    let requirements = requirements(&source(name));
    let mut values = requirements.settings.clone();
    values.extend(given.clone());
    let grants = requirements
        .grants(&self::name(name), &values)
        .unwrap_or_else(|error| panic!("`{name}`: {error}"));
    let bytes = std::fs::read(wasm(name)).expect("the WebAssembly");
    Component {
        source: Source::Blob(Object {
            hash: Hash::of(&bytes),
            size: bytes.len() as u64,
        }),
        world: world(name),
        hosts: Vec::new(),
        names: Vec::new(),
        settings: values
            .into_iter()
            .map(|(setting, value)| (setting, Setting::Value(value)))
            .collect(),
        grants,
        memory: requirements.memory,
    }
}

/// A test locket, and the operator's kernel running `deploy` and, where a test copies,
/// `nix-cache`.
struct Test {
    _locket: Locket,
    operator: Kernel,
    _directory: tempfile::TempDir,
}

/// Returns the test locket with `exeter`, the store host, and the operator's kernel running
/// `deploy` against `program`, and `nix-cache` where `cache`, with the locket's directory under
/// its root and handed the declaration.
async fn built<F>(program: F, cache: bool) -> Test
where
    F: Fn(Command, Vec<u8>) -> BoxFuture<'static, Output> + Send + Sync + 'static,
{
    let mut builder = Locket::builder()
        .seed(17)
        .host(HOST)
        .stores(&[HOST])
        .program("nix", program);
    let mut names = vec![DEPLOY];
    if cache {
        names.push(CACHE);
    }
    for name in &names {
        builder = builder.component(name, wasm(name), &[]);
    }
    let locket = builder.build().await;
    within(120, locket.running()).await;
    let directory = tempfile::tempdir().expect("a temporary directory");
    let directories = kernel::Directories {
        root: directory.path().join("root"),
        state: directory.path().join("state"),
    };
    for path in ["locket", "nix/store"] {
        std::fs::create_dir_all(directories.root.join(path)).expect("the directory");
    }
    let given = BTreeMap::from([
        (PORT.to_owned(), free().to_string()),
        (DIRECTORY.to_owned(), LOCKET.to_owned()),
    ]);
    let components = names
        .iter()
        .map(|component| (name(component), stated(component, &given)));
    let operator = locket.operator(components, directories).await;
    let operator = operator
        .start()
        .await
        .expect("the operator's kernel starts");
    operator
        .declare(locket.sign(locket.declaration()))
        .expect("the operator's kernel takes the declaration");
    Test {
        _locket: locket,
        operator,
        _directory: directory,
    }
}

impl Test {
    /// Has `deploy` evaluate the configurations `hosts`.
    async fn evaluate(&self, hosts: &[&str]) -> Result<Evaluated, Error> {
        let evaluate = Evaluate {
            hosts: hosts.iter().map(|&host| host.to_owned()).collect(),
            apps: Vec::new(),
        };
        let deploy = name(DEPLOY);
        let response = self.operator.request(None, &deploy, evaluate);
        within(90, response).await.map(|response| response.value)
    }

    /// Has `deploy` copy and publish `derivations`.
    async fn build(&self, derivations: &[Derivation]) -> Result<(), Error> {
        let build = Build {
            derivations: derivations.to_vec(),
        };
        let deploy = name(DEPLOY);
        let response = self.operator.request(None, &deploy, build);
        within(90, response).await.map(|response| response.value)
    }

    /// Returns whether `locket:narinfo@1` holds the narinfo of `path`.
    async fn cached(&self, path: &StorePath) -> bool {
        let log = self.operator.log();
        let topic = Narinfo::TOPIC;
        let event = until(|| log.get(&topic, path.hash_part())).await;
        event.is_some_and(|event| event.value.is_some())
    }

    /// Returns every event of `locket:derivation@1`, in order.
    async fn derivations(&self) -> Vec<log::Event> {
        let log = self.operator.log();
        let topic = schema::nix::Derivation::TOPIC;
        until(|| log.range(&topic, Offset::from(0), 4096)).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_configuration_evaluates_to_its_system_its_names_its_firewall_and_what_it_reads() {
    let stand_in = StandIn::default();
    let test = built(
        stand_in.program(Configurations::Printed(exeter()), None),
        false,
    )
    .await;
    let evaluated = test.evaluate(&[HOST]).await.expect("the files evaluate");
    let host = Host {
        system: Derivation {
            path: SYSTEM.into(),
            platform: Platform::X8664Linux,
        },
        network: vec![Network {
            name: "mail.example.org".into(),
            ports: vec![Forward { port: 25, to: 2525 }],
            records: vec![Record {
                name: "mail.example.org".into(),
                kind: Kind::Mx,
                value: "10 mail.example.org".into(),
            }],
        }],
        firewall: Ports {
            tcp: vec![80, 443],
            udp: vec![7842],
        },
        secrets: Secrets {
            services: vec!["resend-key".into()],
            users: vec![("dyl".into(), vec!["netrc".into()])],
        },
    };
    let expected = Evaluated {
        hosts: vec![(HOST.into(), host)],
        apps: Vec::new(),
    };
    assert_eq!(evaluated, expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_configuration_the_flake_lacks_is_rejected() {
    let stand_in = StandIn::default();
    let test = built(
        stand_in.program(Configurations::Printed(exeter()), None),
        false,
    )
    .await;
    assert!(matches!(
        test.evaluate(&[HOST, "york"]).await,
        Err(Error::Reject(_))
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_flake_nix_refuses_to_evaluate_is_rejected_with_nix_s_last_lines() {
    let stand_in = StandIn::default();
    let message = "error: undefined variable 'nixosSystem'";
    let configurations = Configurations::Fails(message.into());
    let test = built(stand_in.program(configurations, None), false).await;
    assert_eq!(
        test.evaluate(&[HOST]).await,
        Err(Error::Reject(message.into()))
    );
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
    let configurations = Configurations::Printed(exeter());
    let test = built(
        stand_in.program(configurations, Some(Arc::clone(&source))),
        true,
    )
    .await;
    let linux = |path: &StorePath| Derivation {
        path: path.to_string(),
        platform: Platform::X8664Linux,
    };
    let derivations = [linux(&c), linux(&b)];
    until(|| test.build(&derivations)).await;
    for path in [&a, &b, &c] {
        assert!(test.cached(path).await, "the cache holds `{path}`");
    }
    let published = test.derivations().await;
    let keys: BTreeSet<String> = published.iter().map(|event| event.key.clone()).collect();
    assert_eq!(published.len(), 2, "{keys:?}");
    assert_eq!(keys, BTreeSet::from([b.to_string(), c.to_string()]));
    assert_eq!(stand_in.count("copy"), 1);
    assert_eq!(test.build(&derivations).await, Ok(()));
    assert_eq!(test.derivations().await.len(), 2);
    assert_eq!(stand_in.count("copy"), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_built_component_imports_and_exports_exactly_what_its_world_wit_states() {
    worlds(&[(DEPLOY, source(DEPLOY))]).await;
}
