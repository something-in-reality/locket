//! nix in memory: the program `nix` as the hosts of a test locket and its command run it, and
//! each host's machine as `nixos` and `nix-darwin` switch it.
//!
//! [`Nix`] answers the evaluation of a locket's files as the test states it, each configuration
//! by name ([`Nix::evaluate`]), and of each app's flake ([`Nix::app`]). A build realises a
//! derivation's output in the store of the host that builds it, under its root: a system's
//! toplevel with its bootspec and fstab, an app's with its `component.wasm`. A substitution
//! realises the path in the store of the host that substitutes it; a copy to a cache copies
//! nothing. Each host's machine is a [`Machine`], every system it runs or builds of one layout, so
//! no switch boots; a reboot it is told of stops the host's kernel and starts it again under a new
//! boot id, running the system its profile names from a counted entry. `sudo` brings a Mac in.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::future::BoxFuture;
use kernel::Command;
use kernel::test::{Builder, Hosts, Output};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::machine::{self, BOOT_ID, Machine, failed, ok};

/// The bootspec every system states: one kernel, initrd and command line, so a switch never boots.
const BOOTSPEC: &str = r#"{"org.nixos.bootspec.v1":{"kernel":"/nix/store/a-linux/bzImage","initrd":"/nix/store/b-initrd/initrd","kernelParams":["console=ttyS0"]}}"#;

/// The fstab every system states: one root, so a switch never boots.
const FSTAB: &str = "none / tmpfs mode=0755 0 0\n";

/// Returns the store path of `name` in the store, its digest derived from `name`: 32 characters
/// of nix's base-32 alphabet.
pub(crate) fn path(name: &str) -> String {
    const ALPHABET: &[u8; 32] = b"0123456789abcdfghijklmnpqrsvwxyz";
    let digest = blake3::hash(name.as_bytes());
    let digest: String = digest.as_bytes()[..32]
        .iter()
        .map(|byte| char::from(ALPHABET[usize::from(byte % 32)]))
        .collect();
    format!("/nix/store/{digest}-{name}")
}

/// Returns what `nix eval --json <directory>#<attribute>` prints of a locket's flake whose hosts
/// evaluate as `hosts` holds them, by name: the attribute `locket.lockets`, each locket's file in
/// `directory` as nix reads it, `locket.toml` by its name or each `chain/<name>.toml` by its stem;
/// or `locket`, those and each host each states, as `hosts` holds it.
pub(crate) fn locket(directory: &Path, attribute: &str, hosts: &BTreeMap<String, Value>) -> String {
    let read = |file: &str| -> Value {
        let text = std::fs::read_to_string(directory.join(file)).expect("a locket's file");
        toml::from_str(&text).expect("TOML")
    };
    let mut lockets = serde_json::Map::new();
    if directory.join("locket.toml").is_file() {
        let stated = read("locket.toml");
        let name = stated["locket"]["name"]
            .as_str()
            .expect("a name")
            .to_owned();
        lockets.insert(name, json!({ "file": "locket.toml", "stated": stated }));
    }
    if let Ok(chain) = std::fs::read_dir(directory.join("chain")) {
        for entry in chain {
            let file = entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned();
            let stem = file.trim_end_matches(".toml").to_owned();
            let file = format!("chain/{file}");
            lockets.insert(stem, json!({ "file": file, "stated": read(&file) }));
        }
    }
    let evaluated: serde_json::Map<String, Value> = (lockets.iter())
        .map(|(locket, read)| {
            let stated = read["stated"]["hosts"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            let evaluated: serde_json::Map<String, Value> = (stated.keys())
                .filter_map(|host| Some((host.clone(), hosts.get(host)?.clone())))
                .collect();
            (locket.clone(), Value::Object(evaluated))
        })
        .collect();
    match attribute {
        "locket.lockets" => Value::Object(lockets).to_string(),
        _ => json!({ "lockets": lockets, "hosts": evaluated }).to_string(),
    }
}

/// Returns the path of the output `out` of the derivation `derivation`.
pub(crate) fn output(derivation: &str) -> String {
    let file = derivation.rsplit('/').next().unwrap_or(derivation);
    let name = file.split_once('-').map_or(file, |(_, name)| name);
    path(&format!("{}-built", name.trim_end_matches(".drv")))
}

/// An app as nix states its flake: its locked address, the store path of its source, its
/// derivation, and the component its output holds.
#[derive(Debug, Clone)]
pub(crate) struct App {
    pub(crate) locked: String,
    pub(crate) source: String,
    pub(crate) derivation: String,
    pub(crate) wasm: Vec<u8>,
}

/// What nix in memory holds.
#[derive(Debug, Default)]
struct State {
    /// Each configuration's evaluation, by its name.
    configurations: BTreeMap<String, Value>,
    /// Each app's flake, by its address.
    apps: BTreeMap<String, App>,
    /// Each host's machine, by its name.
    machines: BTreeMap<String, Machine>,
    /// Each build: the host, and the derivation.
    builds: Vec<(String, String)>,
    /// Whether builds fail.
    failing: bool,
    /// Whether builds wait for [`Nix::release`].
    holding: bool,
    /// The builds waiting, each told whether it fails.
    held: Vec<oneshot::Sender<bool>>,
    /// Each build completed: the host that built, and the derivation.
    completed: Vec<(String, String)>,
    /// Each app's output built, by its path: the store every host substitutes from.
    outputs: BTreeMap<String, Vec<u8>>,
}

/// nix in memory, for each host of a test locket and its command. Clones share it.
#[derive(Clone, Default)]
pub(crate) struct Nix {
    state: Arc<Mutex<State>>,
    hosts: Hosts,
}

impl Nix {
    /// Returns nix in memory for the hosts `hosts`, a handle the builder gave.
    pub(crate) fn new(hosts: Hosts) -> Nix {
        Nix {
            state: Arc::default(),
            hosts,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns `builder` with `nix` and each host's machine's programs.
    pub(crate) fn programs(&self, builder: Builder) -> Builder {
        let mut builder = builder;
        for program in std::iter::once("nix").chain(machine::PROGRAMS) {
            let nix = self.clone();
            builder = builder.host_program(program, move |host, command, _| {
                nix.clone().run(Some(host.to_owned()), command)
            });
        }
        let nix = self.clone();
        builder.program("nix", move |command, _| nix.clone().run(None, command))
    }

    /// Has the host `name` evaluate to `configuration`, as the attribute `locket` of a locket's
    /// flake states a host ([`locket`]).
    pub(crate) fn evaluate(&self, name: &str, configuration: Value) {
        self.state()
            .configurations
            .insert(name.to_owned(), configuration);
    }

    /// Has the flake `address` evaluate to `app`.
    pub(crate) fn app(&self, address: &str, app: App) {
        self.state().apps.insert(address.to_owned(), app);
    }

    /// Sets the machine of `host`: it runs and boots `system`, an image whose toplevel in the
    /// host's store states the bootspec and fstab every built system does, so a switch from it is
    /// in place.
    pub(crate) fn machine(&self, host: &str, system: &str) {
        self.realise(host, system);
        let machine = Machine::new(system);
        self.state().machines.insert(host.to_owned(), machine);
    }

    /// Returns the machine of `host`.
    pub(crate) fn machine_of(&self, host: &str) -> Machine {
        self.state().machines.get(host).cloned().unwrap_or_default()
    }

    /// Returns each build: the host that built, and the derivation.
    pub(crate) fn builds(&self) -> Vec<(String, String)> {
        self.state().builds.clone()
    }

    /// Makes each build fail, as nix fails one, where `failing`.
    pub(crate) fn fail(&self, failing: bool) {
        self.state().failing = failing;
    }

    /// Returns each build completed: the host that built, and the derivation.
    pub(crate) fn completed(&self) -> Vec<(String, String)> {
        self.state().completed.clone()
    }

    /// Holds each build started from now until [`Nix::release`].
    pub(crate) fn hold(&self) {
        self.state().holding = true;
    }

    /// Ends each build held: each fails where `fails`, as one whose machine is lost does, and
    /// completes otherwise. Builds started after are not held.
    pub(crate) fn release(&self, fails: bool) {
        let held = {
            let mut state = self.state();
            state.holding = false;
            std::mem::take(&mut state.held)
        };
        for build in held {
            let _unheard = build.send(fails);
        }
    }

    /// Holds each activation `host` starts until [`Nix::finish`].
    pub(crate) fn hold_switch(&self, host: &str) {
        self.state()
            .machines
            .entry(host.to_owned())
            .or_default()
            .hold();
    }

    /// Ends the activation `host` holds: it runs the system activated, and holds none after.
    pub(crate) fn finish(&self, host: &str) {
        self.state()
            .machines
            .entry(host.to_owned())
            .or_default()
            .finish();
    }

    /// Elapses the trial's timer of `host`: its service activates the system the profile names,
    /// as a switch nobody confirmed reverts.
    pub(crate) fn elapse(&self, host: &str) {
        self.state()
            .machines
            .entry(host.to_owned())
            .or_default()
            .elapse();
    }

    /// Returns the root of `host`, under which its store is.
    fn root(&self, host: &str) -> PathBuf {
        self.hosts.directories(host).root
    }

    /// Realises `path`, the output of `derivation`, in the store of `host`; an app's output also
    /// in the store of each other host ([`Nix::shared`]).
    fn realise(&self, host: &str, path: &str) {
        let directory = self.root(host).join(path.trim_start_matches('/'));
        std::fs::create_dir_all(&directory).expect("the output's directory");
        let wasm = {
            let state = self.state();
            let app = state
                .apps
                .values()
                .find(|app| output(&app.derivation) == path);
            app.map(|app| app.wasm.clone())
        };
        match wasm {
            Some(wasm) => {
                self.shared(path, &wasm);
                std::fs::write(directory.join("component.wasm"), wasm)
            }
            None => std::fs::write(directory.join("boot.json"), BOOTSPEC)
                .and_then(|()| std::fs::create_dir_all(directory.join("etc")))
                .and_then(|()| std::fs::write(directory.join("etc/fstab"), FSTAB)),
        }
        .expect("the output's file");
    }

    /// Models a store every host substitutes from: keeps `wasm` as the app's output `path`, and
    /// writes it under the root of each host that runs or has a machine.
    fn shared(&self, path: &str, wasm: &[u8]) {
        self.state().outputs.insert(path.to_owned(), wasm.to_vec());
        let machines: Vec<String> = self.state().machines.keys().cloned().collect();
        let running = self
            .hosts
            .running()
            .into_iter()
            .map(|host| host.to_string());
        let hosts: std::collections::BTreeSet<String> = running.chain(machines).collect();
        for host in hosts {
            self.substitute(&host);
        }
    }

    /// Writes under the root of `host` each app's output the shared store holds that the host
    /// lacks, as a host made again substitutes what its declaration names.
    fn substitute(&self, host: &str) {
        let outputs = self.state().outputs.clone();
        for (path, wasm) in outputs {
            let directory = self.root(host).join(path.trim_start_matches('/'));
            let file = directory.join("component.wasm");
            if !file.exists() {
                std::fs::create_dir_all(&directory).expect("the output's directory");
                std::fs::write(file, wasm).expect("the output's file");
            }
        }
    }

    /// Runs `command` as nix and the machine of `host` do, or the command's machine where `host`
    /// is `None`.
    fn run(self, host: Option<String>, command: Command) -> BoxFuture<'static, Output> {
        Box::pin(async move {
            let words: Vec<&str> = command.arguments.iter().map(String::as_str).collect();
            if let Some(host) = &host {
                self.substitute(host);
            }
            match command.program.as_str() {
                "nix" => self.nix(host.as_deref(), &words).await,
                program => match host {
                    Some(host) => self.machine_run(&host, program, &words),
                    None => failed("no such program", 127),
                },
            }
        })
    }

    /// Runs `nix` with `words`.
    async fn nix(&self, host: Option<&str>, words: &[&str]) -> Output {
        let has = |word: &str| words.contains(&word);
        if has("eval") && has("--json") {
            let flake = words.iter().find_map(|word| word.split_once('#'));
            let Some((directory, attribute)) = flake else {
                return failed("error: no flake", 1);
            };
            let state = self.state();
            return ok(locket(
                Path::new(directory),
                attribute,
                &state.configurations,
            ));
        }
        if has("flake") && has("metadata") {
            let address = words.last().copied().unwrap_or_default();
            let state = self.state();
            return match state.apps.get(address) {
                Some(app) => ok(json!({ "url": app.locked }).to_string()),
                None => failed("error: no flake", 1),
            };
        }
        if has("flake") && has("prefetch") {
            let locked = words.last().copied().unwrap_or_default();
            let state = self.state();
            let app = state.apps.values().find(|app| app.locked == locked);
            return match app {
                Some(app) => ok(json!({ "storePath": app.source }).to_string()),
                None => failed("error: no flake", 1),
            };
        }
        if has("eval") && has("--raw") {
            let installable = words.last().copied().unwrap_or_default();
            let state = self.state();
            let app = state
                .apps
                .values()
                .find(|app| installable.starts_with(&format!("{}#", app.locked)));
            return match app {
                Some(app) if installable.ends_with(".outPath") => ok(output(&app.derivation)),
                Some(app) => ok(app.derivation.clone()),
                None => failed("error: no derivation", 1),
            };
        }
        if has("build") {
            let installable = words.last().copied().unwrap_or_default();
            if let Some(derivation) = installable
                .strip_suffix("^*")
                .or_else(|| installable.strip_suffix("^out"))
            {
                return self
                    .build(host.unwrap_or("command"), derivation, has("--json"))
                    .await;
            }
            if let Some(host) = host {
                self.realise(host, installable);
            }
            return ok(String::new());
        }
        ok(String::new())
    }

    /// Builds `derivation` on `host`, `command` for the command's machine: realises its output in
    /// the host's store, once a hold is released, and prints it, as JSON where `json`.
    async fn build(&self, host: &str, derivation: &str, json: bool) -> Output {
        let waiting = {
            let mut state = self.state();
            state.builds.push((host.to_owned(), derivation.to_owned()));
            state.holding.then(|| {
                let (sender, receiver) = oneshot::channel();
                state.held.push(sender);
                receiver
            })
        };
        let fails = match waiting {
            Some(released) => released.await.unwrap_or(true),
            None => false,
        };
        if fails || self.state().failing {
            let message = format!("error: builder for '{derivation}' failed with exit code 1");
            let error = json!({ "action": "msg", "level": 0, "msg": message });
            return failed(&format!("@nix {error}"), 1);
        }
        let out = output(derivation);
        if host != "command" {
            self.realise(host, &out);
        }
        self.state()
            .completed
            .push((host.to_owned(), derivation.to_owned()));
        if json {
            let built = json!([{ "drvPath": derivation, "outputs": { "out": out } }]);
            return ok(built.to_string());
        }
        ok(format!("{out}\n"))
    }

    /// Runs `program` with `words` on the machine of `host`. A reboot it is told of boots the
    /// system its profile names, counted, and stops and starts the host's kernel under the new
    /// boot's id.
    fn machine_run(&self, host: &str, program: &str, words: &[&str]) -> Output {
        let (output, booted) = {
            let mut state = self.state();
            let machine = state.machines.entry(host.to_owned()).or_default();
            let output = machine.run(program, words);
            let booted = machine.rebooted().then(|| machine.boot());
            (output, booted)
        };
        if let Some(boot_id) = booted {
            let (hosts, host) = (self.hosts.clone(), host.to_owned());
            tokio::spawn(async move {
                let boot_id = format!("{boot_id}\n");
                hosts.reboot(&host, &[(BOOT_ID, boot_id.as_bytes())]).await;
            });
        }
        output
    }

    /// Runs `command` as the Mac `host` does where the `locket` command runs on it, bringing
    /// itself in: `nix` builds, and `sudo` writes the credential, sets the profile and activates.
    pub(crate) async fn mac(self, host: &str, command: Command) -> Output {
        let words: Vec<&str> = command.arguments.iter().map(String::as_str).collect();
        match (command.program.as_str(), words.as_slice()) {
            ("nix", _) => self.nix(None, &words).await,
            ("nix-store", ["--query", "--requisites", paths @ ..]) => {
                ok(paths.iter().map(|path| format!("{path}\n")).collect())
            }
            ("nix-store", ["--export", ..]) => ok(String::new()),
            ("sudo", [set, "--profile", _, "--set", system])
                if set.ends_with("/sw/bin/nix-env") =>
            {
                let mut state = self.state();
                let machine = state.machines.entry(host.to_owned()).or_default();
                machine.profile = (*system).to_owned();
                ok(String::new())
            }
            ("sudo", [activate]) if activate.ends_with("/activate") => {
                let mut state = self.state();
                let machine = state.machines.entry(host.to_owned()).or_default();
                machine.current = activate.trim_end_matches("/activate").to_owned();
                ok(String::new())
            }
            ("sudo", _) => ok(String::new()),
            _ => failed("no such program", 127),
        }
    }
}
