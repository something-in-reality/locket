//! nix in memory: the program `nix` as the hosts of a test locket and its command run it, and
//! each host's machine as `nixos` and `nix-darwin` switch it.
//!
//! [`Nix`] answers the evaluation of a locket's files as the test states it, each configuration
//! by name ([`Nix::evaluate`]), and of each app's flake ([`Nix::app`]). A build realises a
//! derivation's output in the store of the host that builds it, under its root: a system's
//! toplevel with its `configuration.json`, an app's with its `component.wasm`. A substitution
//! realises the path in the store of the host that substitutes it; a copy to a cache copies
//! nothing. Each host's machine holds the system it runs and the one its profile names, the trial's
//! units and the activation, as `readlink`, `nix-env`, `systemctl`, `systemd-run`, `journalctl`,
//! `launchctl` and `sudo` show and change them; each runs at once and succeeds.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::future::BoxFuture;
use kernel::test::{Builder, Hosts, Output};
use runtime::Command;
use serde_json::{Value, json};
use tokio::sync::oneshot;

/// The programs a host's machine answers, beside `nix`.
pub(crate) const PROGRAMS: [&str; 7] = [
    "nix",
    "nix-env",
    "readlink",
    "systemctl",
    "systemd-run",
    "journalctl",
    "launchctl",
];

/// The link to the system a NixOS host runs.
const CURRENT: &str = "/run/current-system";

/// The service target of nix-darwin's activation job.
const JOB: &str = "system/org.nixos.locket-activate";

/// The layout every system states: no kernel of its own and no mount, so a switch never boots.
const LAYOUT: &str = r#"{"mounts":{}}"#;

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

/// What a host's machine is.
#[derive(Debug, Clone, Default)]
pub(crate) struct Machine {
    /// The system it runs.
    pub(crate) current: String,
    /// The system its profile names, which it boots.
    pub(crate) profile: String,
    /// Whether the trial's timer waits.
    timer: bool,
    /// Whether nix-darwin's activation job has run, and its status.
    exited: Option<i32>,
    /// Whether an activation started waits for [`Nix::finish`].
    holding: bool,
    /// The system an activation held activates.
    pub(crate) activating: Option<String>,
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
        for program in PROGRAMS {
            let nix = self.clone();
            builder = builder.host_program(program, move |host, command, _| {
                nix.clone().run(Some(host.to_owned()), command)
            });
        }
        let nix = self.clone();
        builder.program("nix", move |command, _| nix.clone().run(None, command))
    }

    /// Has the configuration `name` evaluate to `configuration`: `{ system; platform;
    /// requirements }`, as `deploy` asks nix to print it.
    pub(crate) fn evaluate(&self, name: &str, configuration: Value) {
        self.state()
            .configurations
            .insert(name.to_owned(), configuration);
    }

    /// Has the flake `address` evaluate to `app`.
    pub(crate) fn app(&self, address: &str, app: App) {
        self.state().apps.insert(address.to_owned(), app);
    }

    /// Sets the machine of `host`: it runs and boots `system`.
    pub(crate) fn machine(&self, host: &str, system: &str) {
        let machine = Machine {
            current: system.to_owned(),
            profile: system.to_owned(),
            ..Machine::default()
        };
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
        let mut state = self.state();
        state.machines.entry(host.to_owned()).or_default().holding = true;
    }

    /// Ends the activation `host` holds: it runs the system activated, and holds none after.
    pub(crate) fn finish(&self, host: &str) {
        let mut state = self.state();
        let machine = state.machines.entry(host.to_owned()).or_default();
        machine.holding = false;
        if let Some(system) = machine.activating.take() {
            machine.current = system;
        }
    }

    /// Elapses the trial's timer of `host`: its service activates the system the profile names,
    /// as a switch nobody confirmed reverts.
    pub(crate) fn elapse(&self, host: &str) {
        let mut state = self.state();
        let machine = state.machines.entry(host.to_owned()).or_default();
        if machine.timer {
            machine.timer = false;
            machine.current = machine.profile.clone();
        }
    }

    /// Returns the root of `host`, under which its store is.
    fn root(&self, host: &str) -> PathBuf {
        self.hosts.directories(host).root
    }

    /// Realises `path`, the output of `derivation`, in the store of `host`.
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
            Some(wasm) => std::fs::write(directory.join("component.wasm"), wasm),
            None => std::fs::write(directory.join("configuration.json"), LAYOUT),
        }
        .expect("the output's file");
    }

    /// Runs `command` as nix and the machine of `host` do, or the command's machine where `host`
    /// is `None`.
    fn run(self, host: Option<String>, command: Command) -> BoxFuture<'static, Output> {
        Box::pin(async move {
            let words: Vec<&str> = command.arguments.iter().map(String::as_str).collect();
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
            let darwin = words
                .iter()
                .any(|word| word.ends_with("#darwinConfigurations"));
            let state = self.state();
            let printed: serde_json::Map<String, Value> = state
                .configurations
                .iter()
                .filter(|(_, configuration)| {
                    let platform = configuration["platform"].as_str().unwrap_or_default();
                    platform.ends_with("-darwin") == darwin
                })
                .map(|(name, configuration)| (name.clone(), configuration.clone()))
                .collect();
            return ok(Value::Object(printed).to_string());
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

    /// Runs `program` with `words` on the machine of `host`.
    fn machine_run(&self, host: &str, program: &str, words: &[&str]) -> Output {
        let mut state = self.state();
        let machine = state.machines.entry(host.to_owned()).or_default();
        match (program, words) {
            ("readlink", ["-f", ..]) => ok(format!("{}\n{}\n", machine.current, machine.profile)),
            ("readlink", ["-m", running, to]) => ok(format!(
                "{}\n{to}\n",
                running.replace(CURRENT, &machine.current)
            )),
            ("systemctl", ["show", ..]) => ok(shown(machine.timer, machine.activating.is_some())),
            ("systemctl", ["start", "locket-trial.service"]) => {
                machine.current = machine.profile.clone();
                ok(String::new())
            }
            ("systemctl", ["stop", "locket-trial.timer"]) if machine.timer => {
                machine.timer = false;
                ok(String::new())
            }
            ("systemctl", ["stop", "locket-trial.timer"]) => {
                failed("Unit locket-trial.timer not loaded.", 5)
            }
            ("systemctl", _) => ok(String::new()),
            ("systemd-run", [unit, .., switch, _]) => {
                let system = switch.trim_end_matches("/bin/switch-to-configuration");
                let system = system.replace("/nix/var/nix/profiles/system", &machine.profile);
                if words.iter().any(|word| word.starts_with("--on-active=")) {
                    machine.timer = true;
                } else if *unit == "--unit=locket-switch" && machine.holding {
                    machine.activating = Some(system);
                } else if *unit == "--unit=locket-switch" || *unit == "--unit=locket-trial" {
                    machine.current = system;
                }
                ok(String::new())
            }
            ("journalctl", _) => ok(String::new()),
            ("nix-env", [.., "--set", system]) => {
                machine.profile = (*system).to_owned();
                ok(String::new())
            }
            ("launchctl", ["kickstart", JOB]) => {
                machine.current = machine.profile.clone();
                machine.exited = Some(0);
                ok(String::new())
            }
            ("launchctl", ["print", JOB]) => {
                let code = machine
                    .exited
                    .map_or("(never exited)".to_owned(), |code| code.to_string());
                ok(format!(
                    "{JOB} = {{\n\tstate = not running\n\tlast exit code = {code}\n}}\n"
                ))
            }
            _ => failed("no such program", 127),
        }
    }

    /// Runs `command` as the Mac `host` does where the `locket` command runs on it, bringing
    /// itself in: `nix` builds, and `sudo` writes the credential, sets the profile and activates.
    pub(crate) async fn mac(self, host: &str, command: Command) -> Output {
        let words: Vec<&str> = command.arguments.iter().map(String::as_str).collect();
        match (command.program.as_str(), words.as_slice()) {
            ("nix", _) => self.nix(None, &words).await,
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

/// Returns what `systemctl show` prints of the trial's units, its timer waiting where `timer`,
/// and its activation running where `activating`.
fn shown(timer: bool, activating: bool) -> String {
    let timer = if timer { "active" } else { "inactive" };
    let (activation, invocation) = if activating {
        ("activating", "1")
    } else {
        ("inactive", "")
    };
    [
        format!("Id=locket-trial.timer\nActiveState={timer}\nResult=success\nInvocationID=\n"),
        "Id=locket-trial.service\nActiveState=inactive\nResult=success\nInvocationID=\n".into(),
        format!(
            "Id=locket-switch.service\nActiveState={activation}\nResult=success\nInvocationID={invocation}\n"
        ),
    ]
    .join("\n")
}

/// Returns an output of `stdout` with status 0.
pub(crate) fn ok(stdout: String) -> Output {
    Output {
        stdout: stdout.into(),
        ..Output::default()
    }
}

/// Returns an output of `stderr` with `status`.
pub(crate) fn failed(stderr: &str, status: i32) -> Output {
    Output {
        stderr: stderr.into(),
        status,
        ..Output::default()
    }
}
