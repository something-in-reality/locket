//! [`Flake`]: the files of the locket's directory, as nix evaluates them.
//!
//! The locket's file evaluates to the [`Locket`] a test sets ([`Flake::configure`]), and each
//! host to the system of its generation, plus anything a test configures for its modules
//! ([`Flake::evaluate`]). An app is the flake input of its name, which `flake.lock` locks to a
//! flake of the form `github:<owner>/<repo>` ([`lock`]); a flake is a directory in the tree that
//! contains its world and a built component ([`Flake::app`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use manifest::{Class, Evaluation, Input, Locket, Printed, Role, System};
use parking_lot::Mutex;
use schema::Name;
use schema::declaration::Platform;
use schema::nix::StorePath;
use schema::provider::machine::Ports;
use schema::test::path;
use serde_json::json;

/// An app's flake: the directory of its source and its built WebAssembly.
#[derive(Debug, Clone)]
struct App {
    source: PathBuf,
    wasm: PathBuf,
}

/// What the files evaluate to.
#[derive(Debug)]
struct State {
    /// The locket's file.
    locket: Locket,
    /// Each host's evaluation, once it has been evaluated or edited.
    evaluations: BTreeMap<Name, Evaluation>,
    /// Each host's generation, which numbers its system.
    generations: BTreeMap<Name, u32>,
    /// Each app's flake, by its reference.
    apps: BTreeMap<String, App>,
}

impl State {
    /// Returns the evaluation of `host`, as declared or as edited by a test.
    ///
    /// # Panics
    ///
    /// Panics if the locket's files do not declare the host.
    fn evaluation(&mut self, host: &Name) -> &mut Evaluation {
        let declared = self.locket.hosts.get(host);
        let declared = declared.unwrap_or_else(|| panic!("the locket has no host `{host}`"));
        let platform = declared.platform;
        let generation = *self.generations.entry(host.clone()).or_insert(1);
        (self.evaluations)
            .entry(host.clone())
            .or_insert_with(|| Evaluation {
                system: system(host, generation),
                platform,
                hostnames: BTreeMap::new(),
                serve: BTreeMap::new(),
                egress: BTreeMap::new(),
                secrets: BTreeMap::new(),
                derived: BTreeMap::new(),
                buckets: BTreeMap::new(),
                credentials: BTreeMap::new(),
                firewall: Ports {
                    tcp: Vec::new(),
                    udp: Vec::new(),
                },
            })
    }
}

/// The files of the locket's directory, as nix evaluates them. Clones share the same state.
#[derive(Debug, Clone)]
pub(crate) struct Flake {
    /// The locket's directory, which contains `flake.lock`.
    directory: PathBuf,
    state: Arc<Mutex<State>>,
}

impl Flake {
    /// Returns the files of the directory `directory`, whose file evaluates to `locket`.
    pub(crate) fn new(directory: PathBuf, locket: Locket) -> Flake {
        Flake {
            directory,
            state: Arc::new(Mutex::new(State {
                locket,
                evaluations: BTreeMap::new(),
                generations: BTreeMap::new(),
                apps: BTreeMap::new(),
            })),
        }
    }

    /// Edits the locket's file, as nix evaluates it.
    pub(crate) fn configure(&self, edit: impl FnOnce(&mut Locket)) {
        edit(&mut self.state.lock().locket);
    }

    /// Edits the evaluation of `host`: its hostnames, served hostnames, secrets, buckets, firewall
    /// and system. Returns its system.
    ///
    /// # Panics
    ///
    /// Panics if the locket's files do not declare the host `host`.
    pub(crate) fn evaluate(&self, host: &Name, edit: impl FnOnce(&mut Evaluation)) -> System {
        let mut state = self.state.lock();
        let evaluation = state.evaluation(host);
        edit(evaluation);
        evaluation.system.clone()
    }

    /// Changes a module of `host`, so that its next evaluation produces a new system. Returns
    /// its evaluation.
    ///
    /// # Panics
    ///
    /// Panics if the locket's files do not declare the host `host`.
    pub(crate) fn change(&self, host: &Name) -> Evaluation {
        let mut state = self.state.lock();
        let generation = state.generations.entry(host.clone()).or_insert(1);
        *generation += 1;
        let system = system(host, *generation);
        let evaluation = state.evaluation(host);
        evaluation.system = system;
        evaluation.clone()
    }

    /// Registers the app of the flake `reference`, with its source in `source` and its build at
    /// `wasm`.
    pub(crate) fn app(&self, reference: &str, source: PathBuf, wasm: PathBuf) {
        let app = App { source, wasm };
        self.state.lock().apps.insert(reference.to_owned(), app);
    }

    /// Returns the flake whose name, the last segment of its reference, `named` accepts.
    ///
    /// # Panics
    ///
    /// Panics if no flake has such a name.
    fn named(&self, named: impl Fn(&str) -> bool) -> App {
        let state = self.state.lock();
        let mut apps = state.apps.iter();
        let app = apps.find(|(reference, _)| named(name(reference)));
        app.expect("a path of an app is one of its flake's")
            .1
            .clone()
    }
}

impl simulation::Files for Flake {
    fn locket(&self) -> Locket {
        self.state.lock().locket.clone()
    }

    /// Returns the output of `#locket`, or nix's error for an app with no flake input or whose
    /// input is not a known flake.
    ///
    /// # Panics
    ///
    /// Panics if `flake.lock` is not valid JSON.
    fn printed(&self) -> Result<Printed, String> {
        let inputs = inputs(&self.directory);
        let mut state = self.state.lock();
        let locket = state.locket.clone();
        let mut evaluated = BTreeMap::new();
        let builders: BTreeSet<Platform> = (locket.hosts.values())
            .filter(|host| host.roles.contains(&Role::Builder))
            .flat_map(|host| host.builds.iter().copied())
            .collect();
        // The host that serves the relay: lib.nix's `relayerOf`, the first edge that runs NixOS.
        let relayer = (locket.relay.as_ref()).and_then(|_| {
            let relays = |(_, host): &(&Name, &manifest::Host)| {
                host.roles.contains(&Role::Edge) && Class::from(host.platform) == Class::Nixos
            };
            locket.hosts.iter().find(relays).map(|(name, _)| name)
        });
        for host in locket.hosts.keys() {
            let mut evaluation = state.evaluation(host).clone();
            // The relay's passthrough, as `relay.nix` serves it.
            if let Some(relay) = locket.relay.clone().filter(|_| relayer == Some(host)) {
                let forward = schema::test::RELAYING;
                evaluation
                    .serve
                    .insert(relay, BTreeMap::from([(443, forward)]));
            }
            // Each guest's credential, at the path lib.nix's `credentialOf` names.
            let guests = (locket.hosts.iter()).filter(|(_, guest)| {
                let guest = guest.guest.as_ref();
                guest.is_some_and(|guest| guest.host == *host)
            });
            evaluation.credentials = guests
                .map(|(guest, _)| (guest.clone(), format!("{guest}.cred")))
                .collect();
            evaluated.insert(host.clone(), evaluation);
        }
        let mut apps = BTreeMap::new();
        for app in locket.apps.keys() {
            let Some(reference) = inputs.get(app.as_str()) else {
                return Err(format!("error: no flake input `{app}` for the app `{app}`"));
            };
            if !state.apps.contains_key(reference) {
                return Err(format!("error: cannot find flake '{reference}'"));
            }
            let source = source(name(reference));
            let packages = builders.iter().map(|platform| {
                let built = schema::test::built(name(reference), *platform);
                let system = System {
                    path: built.path,
                    derivation: built.derivation.path,
                };
                (*platform, system)
            });
            let packages = packages.collect();
            apps.insert(app.clone(), Input { source, packages });
        }
        let name = locket.name.clone();
        Ok(Printed {
            hosts: BTreeMap::from([(name.clone(), evaluated)]),
            apps: BTreeMap::from([(name.clone(), apps)]),
            lockets: BTreeMap::from([(name, locket)]),
        })
    }

    fn source(&self, path: &StorePath) -> PathBuf {
        self.named(|name| source(name) == *path).source
    }

    fn component(&self, build: &StorePath) -> PathBuf {
        self.named(|name| path(name) == *build).wasm
    }
}

/// Returns the name of the flake `reference`: its last segment, which its store paths are named
/// after.
fn name(reference: &str) -> &str {
    reference.rsplit(['/', ':']).next().unwrap_or(reference)
}

/// Returns the store path of the source of the flake named `name`.
fn source(name: &str) -> StorePath {
    path(&format!("source-{name}"))
}

/// Returns the system of `host` at `generation`.
fn system(host: &Name, generation: u32) -> System {
    System {
        path: path(&format!("system-{host}-{generation}")),
        derivation: path(&format!("system-{host}-{generation}.drv")),
    }
}

/// The lock file of the locket's flake.
const LOCK: &str = "flake.lock";

/// Returns the flake that `flake.lock` in `files` locks each input of the locket's flake to, as
/// `github:<owner>/<repo>`, keyed by the input's name.
///
/// # Panics
///
/// Panics if `flake.lock` exists and is not valid JSON.
fn inputs(files: &Path) -> BTreeMap<String, String> {
    let lock = read(files);
    let nodes = &lock["nodes"];
    let inputs = nodes["root"]["inputs"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let inputs = inputs.into_iter().filter_map(|(input, node)| {
        let locked = &nodes[node.as_str()?]["locked"];
        let reference = format!(
            "github:{}/{}",
            locked["owner"].as_str()?,
            locked["repo"].as_str()?
        );
        Some((input, reference))
    });
    inputs.collect()
}

/// Locks the input `input` of the locket's flake in `files` to the flake `reference`, of the form
/// `github:<owner>/<repo>`, in its `flake.lock`, as `nix flake update` does.
///
/// # Panics
///
/// Panics if `reference` is not of that form, or `flake.lock` cannot be read or written.
pub(crate) fn lock(files: &Path, input: &str, reference: &str) {
    let (owner, repo) = (reference.strip_prefix("github:"))
        .and_then(|reference| reference.split_once('/'))
        .unwrap_or_else(|| panic!("`{reference}` is not `github:<owner>/<repo>`"));
    let mut lock = read(files);
    lock["version"] = json!(7);
    lock["root"] = json!("root");
    lock["nodes"]["root"]["inputs"][input] = json!(input);
    lock["nodes"][input] = json!({
        "locked": { "type": "github", "owner": owner, "repo": repo, "rev": "0c7ydlc" },
        "original": { "type": "github", "owner": owner, "repo": repo },
    });
    let text = serde_json::to_string_pretty(&lock).expect("a lock file is JSON");
    std::fs::write(files.join(LOCK), text).expect("`flake.lock` is written");
}

/// Returns the JSON of `flake.lock` in `files`, or `null` if it does not exist.
///
/// # Panics
///
/// Panics if `flake.lock` exists and is not valid JSON.
fn read(files: &Path) -> serde_json::Value {
    match std::fs::read_to_string(files.join(LOCK)) {
        Ok(text) => serde_json::from_str(&text).expect("`flake.lock` is JSON"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => serde_json::Value::Null,
        Err(error) => panic!("`flake.lock` does not read: {error}"),
    }
}
