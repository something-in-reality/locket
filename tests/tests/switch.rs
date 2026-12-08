//! `nixos` and `nix-darwin` on the test locket, each test named as the rule it states.
//!
//! `store` is the store host and `other` the host switched; `log`, `blob` and the test's own
//! component run on both, and the switching component on `other`. Every program it runs is the
//! stand-in [`Machine`]: the host's links, the trial's units as systemd keeps them, the profile,
//! and the activation, which a test holds, finishes or fails. Each component is declared with the
//! memory and grants its `component.toml` states; the components are built first, by `nix/gate`,
//! and read from `target/wasm32-wasip3/release`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use kernel::Native;
use kernel::proc::Command;
use kernel::test::{Locket, Output};
use locket::declaration::{Declaration, Setting, Signed, Use, World};
use locket::nix::{Stage, StorePath, Switch};
use locket::{Error, Event as _, Principal, native};
use log::{Offset, Put, Topic};
use manifest::Requirements;
use nix_store::cache::PORT;
use wit_parser::{Resolve, WorldItem, WorldKey};

/// The store host.
const STORE: &str = "store";

/// The host switched.
const OTHER: &str = "other";

/// The hosts.
const HOSTS: [&str; 2] = [STORE, OTHER];

/// The test's own component, on every host.
const TEST: &str = "test";

/// The component that switches a NixOS host.
const NIXOS: &str = "nixos";

/// The component that switches a Mac.
const NIX_DARWIN: &str = "nix-darwin";

/// The system the host runs before a switch.
const OLD: &str = "/nix/store/22222222222222222222222222222222-nixos-system-other";

/// The system the declaration states.
const NEW: &str = "/nix/store/11111111111111111111111111111111-nixos-system-other";

/// The link to the system the host runs.
const CURRENT: &str = "/run/current-system";

/// The service target of nix-darwin's activation job.
const JOB: &str = "system/org.nixos.locket-activate";

/// The programs the stand-in machine answers.
const PROGRAMS: [&str; 7] = [
    "nix",
    "nix-env",
    "readlink",
    "systemctl",
    "systemd-run",
    "journalctl",
    "launchctl",
];

/// What a failing activation writes last.
const LINES: &str = "error: the unit `sshd.service` failed to start\nwarning: the host is degraded";

/// The state of the stand-in's activation unit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Activation {
    #[default]
    Inactive,
    Running,
    Failed,
}

/// What the stand-in machine is.
#[derive(Debug, Default)]
struct State {
    /// The system it runs.
    current: String,
    /// The system its profile names.
    profile: String,
    /// Whether the trial's timer waits.
    timer: bool,
    activation: Activation,
    /// The system the activation unit activates.
    activating: String,
    /// Whether an activation started waits for [`Machine::finish`].
    held: bool,
    /// Whether an activation fails, writing [`LINES`].
    fails: bool,
    /// Whether the host was told to reboot.
    rebooted: bool,
    /// The status the activation's launchd job last exited with.
    exited: Option<i32>,
    /// The file the activation's launchd job writes its output to.
    output: PathBuf,
    /// Each command run: its program, then its arguments.
    commands: Vec<Vec<String>>,
}

/// The stand-in machine: a NixOS host's or a Mac's programs as one state.
#[derive(Debug, Clone, Default)]
struct Machine(Arc<Mutex<State>>);

/// Returns an output of `stdout` with status 0.
fn ok(stdout: String) -> Output {
    Output {
        stdout: stdout.into(),
        ..Output::default()
    }
}

/// Returns an output of `stderr` with `status`.
fn failed(stderr: &str, status: i32) -> Output {
    Output {
        stderr: stderr.into(),
        status,
        ..Output::default()
    }
}

impl Machine {
    /// Returns a machine that runs and boots `system`.
    fn new(system: &str) -> Machine {
        let state = State {
            current: system.to_owned(),
            profile: system.to_owned(),
            ..State::default()
        };
        Machine(Arc::new(Mutex::new(state)))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().expect("the machine")
    }

    /// Runs `command` as the host does.
    fn run(&self, command: Command) -> Output {
        let mut state = self.state();
        let words: Vec<&str> = command.arguments.iter().map(String::as_str).collect();
        let ran = [command.program.clone()]
            .into_iter()
            .chain(command.arguments.clone());
        state.commands.push(ran.collect());
        match (command.program.as_str(), words.as_slice()) {
            ("readlink", ["-f", ..]) => ok(format!("{}\n{}\n", state.current, state.profile)),
            ("readlink", ["-m", running, to]) => ok(format!(
                "{}\n{to}\n",
                running.replace(CURRENT, &state.current)
            )),
            ("systemctl", ["show", ..]) => ok(state.shown()),
            ("systemctl", ["reset-failed", ..]) => {
                state.activation = Activation::Inactive;
                ok(String::new())
            }
            ("systemctl", ["start", "locket-trial.service"]) => {
                state.current = state.profile.clone();
                ok(String::new())
            }
            ("systemctl", ["stop", "locket-trial.timer"]) if state.timer => {
                state.timer = false;
                ok(String::new())
            }
            ("systemctl", ["stop", "locket-trial.timer"]) => {
                failed("Unit locket-trial.timer not loaded.", 5)
            }
            ("systemctl", ["reboot"]) => {
                state.rebooted = true;
                ok(String::new())
            }
            ("systemd-run", [unit, .., switch_to_configuration, _]) => {
                let system =
                    switch_to_configuration.trim_end_matches("/bin/switch-to-configuration");
                let system = system.replace("/nix/var/nix/profiles/system", &state.profile);
                if words.iter().any(|word| word.starts_with("--on-active=")) {
                    state.timer = true;
                } else if *unit == "--unit=locket-switch" {
                    state.activation = Activation::Running;
                    state.activating = system;
                    if !state.held {
                        state.end();
                    }
                } else if *unit == "--unit=locket-trial" {
                    state.current = system;
                }
                ok(String::new())
            }
            ("journalctl", _) => ok(format!("{LINES}\n")),
            ("nix", _) => ok(String::new()),
            ("nix-env", [.., "--set", system]) => {
                state.profile = (*system).to_owned();
                ok(String::new())
            }
            ("launchctl", ["kickstart", JOB]) if state.fails => {
                std::fs::write(&state.output, format!("{LINES}\n")).expect("the job's output");
                state.exited = Some(1);
                ok(String::new())
            }
            ("launchctl", ["kickstart", JOB]) => {
                state.current = state.profile.clone();
                state.exited = Some(0);
                ok(String::new())
            }
            ("launchctl", ["print", JOB]) => {
                let code = state
                    .exited
                    .map_or("(never exited)".to_owned(), |code| code.to_string());
                ok(format!(
                    "{JOB} = {{\n\tstate = not running\n\tlast exit code = {code}\n}}\n"
                ))
            }
            _ => failed("no such program", 127),
        }
    }

    /// Holds each activation started until [`Machine::finish`].
    fn hold(&self) {
        self.state().held = true;
    }

    /// Makes each activation fail, writing [`LINES`].
    fn fail(&self) {
        self.state().fails = true;
    }

    /// Ends the activation held.
    fn finish(&self) {
        let mut state = self.state();
        state.held = false;
        state.end();
    }

    /// Elapses the trial's timer, whose service activates the system the profile names.
    fn elapse(&self) {
        let mut state = self.state();
        if state.timer {
            state.timer = false;
            state.current = state.profile.clone();
        }
    }

    /// Boots the system the profile names, with no transient unit.
    fn boot(&self) {
        let mut state = self.state();
        state.current = state.profile.clone();
        state.timer = false;
        state.activation = Activation::Inactive;
        state.rebooted = false;
    }

    /// Boots the system it ran before, which its boot falls back to, with no transient unit.
    fn fall_back(&self) {
        let mut state = self.state();
        state.timer = false;
        state.activation = Activation::Inactive;
        state.rebooted = false;
    }

    /// Returns the system it runs and the one its profile names.
    fn systems(&self) -> (String, String) {
        let state = self.state();
        (state.current.clone(), state.profile.clone())
    }

    /// Returns how many commands ran with each of `words` among their program and arguments.
    fn count(&self, words: &[&str]) -> usize {
        let state = self.state();
        let all =
            |command: &&Vec<String>| words.iter().all(|word| command.iter().any(|w| w == word));
        state.commands.iter().filter(all).count()
    }

    /// Returns each command run.
    fn commands(&self) -> Vec<Vec<String>> {
        self.state().commands.clone()
    }
}

impl State {
    /// Ends the activation: the host runs the system activated, which failed where it fails.
    fn end(&mut self) {
        if self.activation != Activation::Running {
            return;
        }
        self.current = self.activating.clone();
        self.activation = if self.fails {
            Activation::Failed
        } else {
            Activation::Inactive
        };
    }

    /// Returns what `systemctl show` prints of the trial's units.
    fn shown(&self) -> String {
        let timer = if self.timer { "active" } else { "inactive" };
        let (activation, result, invocation) = match self.activation {
            Activation::Inactive => ("inactive", "success", ""),
            Activation::Running => ("activating", "success", "1"),
            Activation::Failed => ("failed", "exit-code", "1"),
        };
        [
            format!("Id=locket-trial.timer\nActiveState={timer}\nResult=success\nInvocationID=\n"),
            "Id=locket-trial.service\nActiveState=inactive\nResult=success\nInvocationID=\n".into(),
            format!(
                "Id=locket-switch.service\nActiveState={activation}\nResult={result}\nInvocationID={invocation}\n"
            ),
        ]
        .join("\n")
    }
}

/// The test's own component: it reads and publishes the topics the tests assert on.
struct Probe;

impl Native for Probe {
    fn name(&self) -> &str {
        TEST
    }

    fn handle(
        &self,
        _: Principal,
        _: kernel::Message,
    ) -> BoxFuture<'static, locket::Result<kernel::Message>> {
        Box::pin(async { Err(Error::Reject("the test exports nothing".into())) })
    }

    fn apply(&self, _: Arc<Declaration>) {}
}

/// Returns the topics the test's own component uses, and how.
fn granted() -> BTreeMap<String, BTreeSet<Use>> {
    [
        (Signed::TOPIC, &[Use::Read, Use::Produce][..]),
        (Switch::TOPIC, &[Use::Read]),
    ]
    .into_iter()
    .map(|(topic, uses)| (topic.to_owned(), uses.iter().copied().collect()))
    .collect()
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

/// Returns what the `component.toml` of the component `name` states.
fn requirements(name: &str) -> Requirements {
    let path = source(name).join(Requirements::FILE);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("`{}` does not read: {error}", path.display()));
    Requirements::parse(&text).unwrap_or_else(|error| panic!("`{name}`: {error}"))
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
            Err(error) => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "still failing: {error:?}"
                );
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Returns what `read` returns once `holds` is true of it, reading again for two minutes.
async fn once<T: Debug, F: Future<Output = T>>(
    mut read: impl FnMut() -> F,
    holds: impl Fn(&T) -> bool,
) -> T {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    loop {
        let read = read().await;
        if holds(&read) {
            return read;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "never held: {read:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A test locket running one switching component on [`OTHER`], whose programs are a
/// [`Machine`]'s.
struct Test {
    locket: Locket,
    logs: BTreeMap<String, log::native::Component>,
    /// The declaration the hosts hold.
    declaration: Declaration,
    _directory: tempfile::TempDir,
}

/// Returns the running test locket with the component `name` on [`OTHER`], as its
/// `component.toml` states it, whose programs are `machine`'s.
async fn built(name: &str, machine: &Machine) -> Test {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let logs: BTreeMap<String, log::native::Component> = HOSTS
        .iter()
        .map(|&host| {
            let log = log::native::Component::new(host, directory.path().join(host), now);
            (host.to_owned(), log)
        })
        .collect();
    let mut builder = Locket::builder().seed(14);
    for host in HOSTS {
        builder = builder.host(host);
    }
    for program in PROGRAMS {
        let machine = machine.clone();
        builder = builder.program(program, move |command, _| {
            std::future::ready(machine.run(command))
        });
    }
    let (made, held) = (logs.clone(), logs.clone());
    let requirements = requirements(name);
    let locket = builder
        .stores(&[STORE])
        .native(&HOSTS, native::log(), move |host: &str| made[host].clone())
        .native(&HOSTS, native::blob(), move |host: &str| {
            blob::Component::new(host, held[host].log())
        })
        .native(&HOSTS, World::default(), |_: &str| Probe)
        .edit(TEST, |test| test.grants.topics = granted())
        .component(name, wasm(name), &[OTHER])
        .edit(name, move |component| {
            component.memory = requirements.memory;
            component.grants = requirements.grants;
            let port = Setting::Value("5000".into());
            component.settings = BTreeMap::from([(PORT.to_owned(), port)]);
        })
        .build()
        .await;
    within(60, locket.running()).await;
    let root = locket.directories(OTHER).root;
    machine.state().output = root.join("var/log/locket/activate.log");
    let declaration = locket.declaration().clone();
    let test = Test {
        locket,
        logs,
        declaration,
        _directory: directory,
    };
    test.boot_id("1");
    test
}

impl Test {
    /// Returns the log of the store host.
    fn log(&self) -> log::Log {
        self.logs[STORE].log()
    }

    /// Hands every host the declaration, its serial one more, as `edit` changes it.
    fn declare(&mut self, edit: impl FnOnce(&mut Declaration)) {
        self.declaration.serial += 1;
        edit(&mut self.declaration);
        self.locket.declare(&self.declaration);
    }

    /// States `system` as [`OTHER`]'s, and publishes the declaration signed on
    /// `locket:declaration@1`.
    async fn switch_to(&mut self, system: &str) {
        self.declare(|declaration| {
            let host = declaration.hosts.get_mut(OTHER).expect("the host switched");
            host.system = Some(StorePath(system.into()));
        });
        let signed = locket::encode(&self.locket.sign(&self.declaration));
        let log = self.log();
        let put = || Put {
            topic: named(Signed::TOPIC),
            key: None,
            value: Some(signed.clone()),
            when: None,
        };
        until(|| log.append(TEST, vec![put()])).await;
    }

    /// Writes `boot_id` as the boot [`OTHER`] runs.
    fn boot_id(&self, boot_id: &str) {
        let random = self
            .locket
            .directories(OTHER)
            .root
            .join("proc/sys/kernel/random");
        std::fs::create_dir_all(&random).expect("the directory of the boot id");
        std::fs::write(random.join("boot_id"), format!("{boot_id}\n")).expect("the boot id");
    }

    /// Restarts the instance of `component`: hands every host the declaration with its memory
    /// changed.
    fn restart(&mut self, component: &str) {
        self.declare(|declaration| {
            let component = declaration
                .components
                .get_mut(component)
                .expect("the component");
            component.memory += 1 << 20;
        });
    }

    /// Returns each switch of [`OTHER`], in order.
    async fn switches(&self) -> Vec<Switch> {
        let (log, topic) = (self.log(), named(Switch::TOPIC));
        let events = until(|| log.range(TEST, &topic, Offset::from(0), 4096)).await;
        let of = events
            .into_iter()
            .filter(|event| event.key.as_deref() == Some(OTHER));
        let decode = |value: Vec<u8>| locket::decode(&value).expect("a switch");
        of.filter_map(|event| event.value).map(decode).collect()
    }

    /// Returns each stage of [`OTHER`]'s switches to `system`, once the newest has ended.
    async fn ended(&self, system: &str) -> Vec<Stage> {
        let ended = |switches: &Vec<Switch>| {
            matches!(
                switches.last(),
                Some(Switch {
                    stage: Stage::Done(_),
                    ..
                })
            )
        };
        let switches = once(|| self.switches(), ended).await;
        let to = switches
            .into_iter()
            .filter(|switch| switch.system.0 == system);
        to.map(|switch| switch.stage).collect()
    }

    /// Cuts [`OTHER`] off from the store host, or joins them again.
    fn cut(&self, cut: bool) {
        let (store, other) = (self.locket.host(STORE).id(), self.locket.host(OTHER).id());
        if cut {
            self.locket.network().partition(store, other);
        } else {
            self.locket.network().heal(store, other);
        }
    }
}

/// Returns whether the stand-in's activation runs.
fn activating(machine: &Machine) -> impl Fn() -> std::future::Ready<bool> {
    let machine = machine.clone();
    move || std::future::ready(machine.state().activation == Activation::Running)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_told_a_new_system_substitutes_switches_confirms_and_publishes_each_stage_and_the_system_it_runs()
 {
    let machine = Machine::new(OLD);
    let mut test = built(NIXOS, &machine).await;
    test.switch_to(NEW).await;
    let stages = test.ended(NEW).await;
    assert_eq!(
        stages,
        [
            Stage::Substituting,
            Stage::Switching,
            Stage::Confirming,
            Stage::Done(Ok(()))
        ]
    );
    assert_eq!(machine.systems(), (NEW.to_owned(), NEW.to_owned()));
    let substituted = [
        "nix",
        "build",
        "--substituters",
        "http://127.0.0.1:5000?trusted=1",
        NEW,
    ];
    assert_eq!(machine.count(&substituted), 1);
    assert_eq!(
        machine.count(&["--unit=locket-trial", "--on-active=600"]),
        1
    );
    assert_eq!(machine.count(&["--unit=locket-switch", "test"]), 1);
    assert_eq!(machine.count(&["stop", "locket-trial.timer"]), 1);
    let installed = format!("{NEW}/bin/switch-to-configuration");
    assert_eq!(
        machine.count(&["--unit=locket-boot", &installed, "boot"]),
        1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_that_already_runs_the_declared_system_publishes_nothing_and_runs_nothing_but_what_observes_it()
 {
    let machine = Machine::new(NEW);
    let mut test = built(NIXOS, &machine).await;
    test.switch_to(NEW).await;
    let observed = {
        let machine = machine.clone();
        move || std::future::ready(machine.count(&["systemctl", "show"]) > 0)
    };
    once(observed, |observed| *observed).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let switches = test.switches().await;
    assert!(switches.is_empty(), "{switches:?}");
    let observing = |command: &Vec<String>| {
        matches!(
            command
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice(),
            ["readlink", "-f" | "-m", ..] | ["systemctl", "show", ..]
        )
    };
    let commands = machine.commands();
    assert!(commands.iter().all(observing), "{commands:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_switch_whose_activation_fails_publishes_why_and_the_host_runs_the_system_it_ran() {
    let machine = Machine::new(OLD);
    machine.fail();
    let mut test = built(NIXOS, &machine).await;
    test.switch_to(NEW).await;
    let stages = test.ended(NEW).await;
    let failed = Stage::Done(Err(format!("activation failed: {LINES}")));
    assert_eq!(stages, [Stage::Substituting, Stage::Switching, failed]);
    assert_eq!(machine.systems(), (OLD.to_owned(), OLD.to_owned()));
    assert_eq!(machine.count(&["start", "locket-trial.service"]), 1);
    assert_eq!(machine.count(&["nix-env"]), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trial_the_host_cannot_confirm_reverts_by_itself_and_the_revert_is_published_once_the_host_can_publish()
 {
    let machine = Machine::new(OLD);
    machine.hold();
    let mut test = built(NIXOS, &machine).await;
    test.switch_to(NEW).await;
    once(activating(&machine), |running| *running).await;
    test.cut(true);
    machine.finish();
    tokio::time::sleep(Duration::from_secs(8)).await;
    machine.elapse();
    test.cut(false);
    let stages = test.ended(NEW).await;
    let reverted = Stage::Done(Err("not confirmed within 600s; reverted".into()));
    assert_eq!(stages, [Stage::Substituting, Stage::Switching, reverted]);
    assert_eq!(machine.systems(), (OLD.to_owned(), OLD.to_owned()));
    assert_eq!(machine.count(&["nix-env"]), 0);
}

/// Returns the test locket with [`OTHER`] running `machine`, told [`NEW`], which boots another
/// kernel than [`OLD`], once it has asked the machine to reboot.
async fn rebooting(machine: &Machine) -> Test {
    let mut test = built(NIXOS, machine).await;
    let store = test.locket.directories(OTHER).root.join("nix/store");
    for (system, kernel) in [(OLD, "a-linux-6.18"), (NEW, "c-linux-7.3.7")] {
        let toplevel = store.join(system.trim_start_matches("/nix/store/"));
        std::fs::create_dir_all(&toplevel).expect("the toplevel is created");
        let layout = serde_json::json!({ "boot": {
            "kernel": format!("/nix/store/{kernel}/bzImage"),
            "initrd": "/nix/store/b-initrd/initrd",
            "params": "console=ttyS0",
        } });
        std::fs::write(toplevel.join("configuration.json"), layout.to_string())
            .expect("the layout is written");
    }
    test.switch_to(NEW).await;
    let rebooted = {
        let machine = machine.clone();
        move || std::future::ready(machine.state().rebooted)
    };
    once(rebooted, |rebooted| *rebooted).await;
    assert_eq!(machine.systems(), (OLD.to_owned(), NEW.to_owned()));
    test
}

/// The stage a switch publishes before it reboots the host from the boot `1`.
fn rebooted_from_the_first_boot() -> Stage {
    Stage::Rebooting {
        boot_id: "1".into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_system_that_changes_the_kernel_or_a_filesystem_is_booted_into_not_switched_to() {
    let machine = Machine::new(OLD);
    let mut test = rebooting(&machine).await;
    machine.boot();
    test.boot_id("2");
    test.restart(NIXOS);
    let stages = test.ended(NEW).await;
    let rebooting = rebooted_from_the_first_boot();
    assert_eq!(
        stages,
        [Stage::Substituting, rebooting, Stage::Done(Ok(()))]
    );
    assert_eq!(machine.systems(), (NEW.to_owned(), NEW.to_owned()));
    assert_eq!(machine.count(&["--unit=locket-switch"]), 0);
    assert_eq!(machine.count(&["--on-active=600"]), 0);
    let installed = format!("{NEW}/bin/switch-to-configuration");
    assert_eq!(
        machine.count(&["--unit=locket-boot", &installed, "boot"]),
        1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_that_comes_back_on_the_old_system_publishes_the_failure_once_and_does_not_reboot_again()
 {
    let machine = Machine::new(OLD);
    let mut test = rebooting(&machine).await;
    machine.fall_back();
    test.boot_id("2");
    test.restart(NIXOS);
    let stages = test.ended(NEW).await;
    let fell_back = Stage::Done(Err(format!("boot fell back to `{OLD}`")));
    assert_eq!(
        stages,
        [
            Stage::Substituting,
            rebooted_from_the_first_boot(),
            fell_back
        ]
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(test.switches().await.len(), 3);
    assert_eq!(machine.count(&["systemctl", "reboot"]), 1);
    assert_eq!(machine.systems().0, OLD);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_component_restarted_while_the_trial_runs_resumes_and_confirms_and_does_not_switch_twice()
{
    let machine = Machine::new(OLD);
    machine.hold();
    let mut test = built(NIXOS, &machine).await;
    test.switch_to(NEW).await;
    once(activating(&machine), |running| *running).await;
    test.restart(NIXOS);
    tokio::time::sleep(Duration::from_secs(1)).await;
    machine.finish();
    let stages = test.ended(NEW).await;
    assert_eq!(
        stages,
        [
            Stage::Substituting,
            Stage::Switching,
            Stage::Confirming,
            Stage::Done(Ok(()))
        ]
    );
    assert_eq!(machine.systems(), (NEW.to_owned(), NEW.to_owned()));
    assert_eq!(machine.count(&["--on-active=600"]), 1);
    assert_eq!(machine.count(&["--unit=locket-switch"]), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn nix_darwin_substitutes_sets_the_profile_activates_and_publishes_the_outcome() {
    let machine = Machine::new(OLD);
    let mut test = built(NIX_DARWIN, &machine).await;
    test.switch_to(NEW).await;
    let stages = test.ended(NEW).await;
    assert_eq!(
        stages,
        [Stage::Substituting, Stage::Switching, Stage::Done(Ok(()))]
    );
    assert_eq!(machine.systems(), (NEW.to_owned(), NEW.to_owned()));
    let observing = |command: &Vec<String>| {
        matches!(
            command
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice(),
            ["readlink", ..] | ["launchctl", "print", ..]
        )
    };
    let switched: Vec<String> = machine
        .commands()
        .into_iter()
        .filter(|command| !observing(command))
        .map(|command| command[..2].join(" "))
        .collect();
    assert_eq!(
        switched,
        [
            "nix --extra-experimental-features",
            "nix-env --profile",
            "launchctl kickstart"
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_activation_of_nix_darwin_is_published_with_its_last_lines() {
    let machine = Machine::new(OLD);
    machine.fail();
    let mut test = built(NIX_DARWIN, &machine).await;
    test.switch_to(NEW).await;
    let stages = test.ended(NEW).await;
    let failed = Stage::Done(Err(format!("activation failed: {LINES}")));
    assert_eq!(stages, [Stage::Substituting, Stage::Switching, failed]);
    assert_eq!(machine.count(&["launchctl", "kickstart"]), 1);
}

/// Returns whether `interface` is of `wasi:cli`, `wasi:clocks` or `wasi:random`, at any version:
/// the kernel serves them to every component with no grant, and Rust's std imports them.
fn served(interface: &str) -> bool {
    ["wasi:cli/", "wasi:clocks/", "wasi:random/"]
        .iter()
        .any(|package| interface.starts_with(package))
}

/// Returns the interfaces `world.wit` of the component `name` imports and exports, but those
/// [`served`] names.
fn stated(name: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut resolve = Resolve::default();
    let (package, _) = resolve.push_dir(source(name)).expect("the world resolves");
    let world = resolve
        .select_world(&[package], None)
        .expect("the package states one world");
    let world = &resolve.worlds[world];
    let interface = |(key, item): (&WorldKey, &WorldItem)| {
        matches!(item, WorldItem::Interface { .. }).then(|| resolve.name_world_key(key))
    };
    let unserved = |interface: &String| !served(interface);
    let imports = world
        .imports
        .iter()
        .filter_map(interface)
        .filter(unserved)
        .collect();
    let exports = world
        .exports
        .iter()
        .filter_map(interface)
        .filter(unserved)
        .collect();
    (imports, exports)
}

#[tokio::test(flavor = "multi_thread")]
async fn each_built_component_imports_and_exports_exactly_what_its_world_wit_states() {
    let names = [NIXOS, NIX_DARWIN];
    let mut builder = Locket::builder().host(STORE);
    for name in names {
        builder = builder.component(name, wasm(name), &[]);
    }
    let locket = builder.build().await;
    let unserved = |interfaces: &[String]| -> BTreeSet<String> {
        interfaces
            .iter()
            .filter(|interface| !served(interface))
            .cloned()
            .collect()
    };
    for name in names {
        let built = &locket.declaration().components[name].world;
        let built = (unserved(&built.imports), unserved(&built.exports));
        assert_eq!(
            built,
            stated(name),
            "`{name}`: the built component, then its world.wit"
        );
    }
}
