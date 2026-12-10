//! `nixos` and `nix-darwin` on the test locket, each test named as the rule it states.
//!
//! `store` is the store host and the builder, and `other` the host switched; `log`, `blob` and the
//! test's own component run on both, `nix` on `store`, whose store holds every path, and the
//! switching component on `other`, which fetches through `nix`'s `locket:nix/store`. Every program
//! `other` runs is the stand-in [`Machine`]: the host's links, the trial's units as systemd keeps them, the profile,
//! the activation, which a test holds, finishes or fails, and the boot's assessment, which a
//! test's boot makes counted. Each component is declared with the
//! memory and grants its `component.toml` states; the components are built first, by `nix/gate`,
//! and read from `target/wasm32-wasip3/release`.

mod common;

use std::fmt::Debug;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::machine::LINES;
use common::{TEST, granted, once, place, source, within, worlds};
use identity::{Root, Seed};
use kernel::Command;
use kernel::test::{Locket, Output};
use schema::Event as _;
use schema::declaration::{Built, Platform, Signed, Use, World};
use schema::nix::{Derivation, Stage, StorePath, Switch};

/// The store host.
const STORE: &str = "store";

/// The host switched.
const OTHER: &str = "other";

/// The hosts.
const HOSTS: [&str; 2] = [STORE, OTHER];

/// The component that switches a NixOS host.
const NIXOS: &str = "nixos";

/// The component that switches a Mac.
const NIX_DARWIN: &str = "nix-darwin";

/// The builder's component, which exports `locket:nix/store`.
const NIX: &str = "nix";

/// The system the host runs before a switch.
const OLD: &str = "/nix/store/22222222222222222222222222222222-nixos-system-other";

/// The system the declaration states.
const NEW: &str = "/nix/store/11111111111111111111111111111111-nixos-system-other";

/// The stand-in machine of [`OTHER`], which every program it runs reaches, `nix` among them.
/// Clones share it.
#[derive(Debug, Clone, Default)]
struct Machine(Arc<Mutex<common::machine::Machine>>);

impl Machine {
    /// Returns a machine that runs and boots `system`.
    fn new(system: &str) -> Machine {
        Machine(Arc::new(Mutex::new(common::machine::Machine::new(system))))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, common::machine::Machine> {
        self.0.lock().expect("the machine")
    }

    /// Runs `command` as the host does.
    fn run(&self, command: &Command) -> Output {
        let words: Vec<&str> = command.arguments.iter().map(String::as_str).collect();
        self.state().run(&command.program, &words)
    }

    /// Holds each activation started until [`Machine::finish`].
    fn hold(&self) {
        self.state().hold();
    }

    /// Makes each activation fail, writing [`LINES`].
    fn fail(&self) {
        self.state().fail();
    }

    /// Ends the activation held.
    fn finish(&self) {
        self.state().finish();
    }

    /// Elapses the trial's timer, whose service activates the system the profile names.
    fn elapse(&self) {
        self.state().elapse();
    }

    /// Boots the system the profile names from its counted entry; returns the boot's id.
    fn boot(&self) -> String {
        self.state().boot()
    }

    /// Boots the system it ran before, whose entry was blessed; returns the boot's id.
    fn fall_back(&self) -> String {
        self.state().fall_back()
    }

    /// Returns whether the boot it runs was confirmed.
    fn confirmed(&self) -> bool {
        self.state().confirmed()
    }

    /// Returns the system it runs and the one its profile names.
    fn systems(&self) -> (String, String) {
        let state = self.state();
        (state.current.clone(), state.profile.clone())
    }

    /// Returns how many commands ran with each of `words` among their program and arguments.
    fn count(&self, words: &[&str]) -> usize {
        self.state().count(words)
    }

    /// Returns each command run.
    fn commands(&self) -> Vec<Vec<String>> {
        self.state().commands()
    }
}

/// A test locket running one switching component on [`OTHER`], whose programs are a
/// [`Machine`]'s.
type Test = common::Test;

/// Returns the running test locket with the component `name` on [`OTHER`], as its
/// `component.toml` states it, whose programs are `machine`'s.
async fn built(name: &str, machine: &Machine) -> Test {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let mut builder = Locket::builder().seed(14);
    for host in HOSTS {
        builder = builder.host(host);
    }
    for program in common::machine::PROGRAMS {
        let machine = machine.clone();
        builder = builder.program(program, move |command, _| {
            std::future::ready(machine.run(&command))
        });
    }
    for program in ["nix", "nix-store"] {
        let machine = machine.clone();
        builder = builder.host_program(program, move |host, command, _| {
            let output = if host == OTHER {
                machine.run(&command)
            } else {
                Output::default()
            };
            std::future::ready(output)
        });
    }
    let builder = builder
        .stores(&[STORE])
        .builders(&[STORE])
        .principal(TEST, &HOSTS, World::default())
        .edit(TEST, |test| {
            test.grants.topics = granted(&[
                (Signed::TOPIC, &[Use::Read, Use::Produce]),
                (Switch::TOPIC, &[Use::Read]),
            ]);
        });
    let builder = place(builder, NIX, &source(NIX), &[STORE], &[]);
    let locket = place(builder, name, &source(name), &[OTHER], &[])
        .build()
        .await;
    within(60, locket.running()).await;
    let root = locket.directories(OTHER).root;
    machine.state().output = Some(root.join("var/log/locket/activate.log"));
    let test = Test::new(locket, directory, ());
    test.boot_id("1");
    test
}

impl Test {
    /// States `system` as [`OTHER`]'s at the next serial, and publishes the declaration signed on
    /// `locket:declaration@2`.
    async fn switch_to(&mut self, system: &str) {
        self.declare(|declaration| {
            let host = declaration.hosts.get_mut(OTHER).expect("the host switched");
            host.system = Some(Built {
                path: StorePath(system.into()),
                derivation: Derivation {
                    path: StorePath(format!("{system}.drv")),
                    platform: Platform::X86_64Linux,
                },
            });
        });
        self.publish(&self.signed()).await;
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
        let events = self.events(&Switch::TOPIC).await;
        let of = events.into_iter().filter(|event| event.key == OTHER);
        let decode = |value: Vec<u8>| schema::decode(&value).expect("a switch");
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
            .filter(|switch| switch.system.as_ref().is_some_and(|to| to.0 == system));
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
    move || std::future::ready(machine.state().activating().is_some())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_told_a_new_system_fetches_switches_confirms_and_publishes_each_stage_and_the_system_it_runs()
 {
    let machine = Machine::new(OLD);
    let mut test = built(NIXOS, &machine).await;
    test.switch_to(NEW).await;
    let stages = test.ended(NEW).await;
    assert_eq!(
        stages,
        [
            Stage::Fetching,
            Stage::Switching,
            Stage::Confirming,
            Stage::Done(Ok(()))
        ]
    );
    assert_eq!(machine.systems(), (NEW.to_owned(), NEW.to_owned()));
    let fetched = ["nix-store", "--check-validity", "--print-invalid", NEW];
    assert_eq!(machine.count(&fetched), 1);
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
async fn a_host_that_already_runs_the_declared_system_publishes_that_it_runs_it_once_a_serial_and_runs_nothing_but_what_observes_it()
 {
    let observing = |command: &Vec<String>| {
        matches!(
            command
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice(),
            ["readlink", "-f" | "-m", ..]
                | ["nix-store", ..]
                | ["systemctl", "show", ..]
                | ["systemd-bless-boot", "status"]
                | ["launchctl", "print", ..]
        )
    };
    for name in [NIXOS, NIX_DARWIN] {
        let machine = Machine::new(NEW);
        let mut test = built(name, &machine).await;
        test.switch_to(NEW).await;
        let ran = [Stage::Fetching, Stage::Done(Ok(()))];
        assert_eq!(test.ended(NEW).await, ran, "{name}");
        test.publish(&test.signed()).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(test.switches().await.len(), 2, "{name}");
        let commands = machine.commands();
        assert!(commands.iter().all(observing), "{name}: {commands:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_declaration_the_locket_s_key_did_not_sign_switches_no_host() {
    let machine = Machine::new(OLD);
    let mut test = built(NIXOS, &machine).await;
    let mut forged = test.declaration.clone();
    forged.serial += 1;
    let host = forged.hosts.get_mut(OTHER).expect("the host switched");
    host.system = Some(Built {
        path: StorePath(NEW.into()),
        derivation: Derivation {
            path: StorePath(format!("{NEW}.drv")),
            platform: Platform::X86_64Linux,
        },
    });
    let other = Seed::<Root>::from_hex(&"0b".repeat(32)).expect("a seed");
    let other = other.child(&schema::Name::from_static("test"));
    test.publish(&Signed::sign(&forged, &other)).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let commands = machine.commands();
    assert!(commands.is_empty(), "{commands:?}");
    assert!(test.switches().await.is_empty());
    test.switch_to(NEW).await;
    assert_eq!(test.ended(NEW).await.last(), Some(&Stage::Done(Ok(()))));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_switch_whose_activation_fails_publishes_why_and_the_host_runs_the_system_it_ran() {
    let machine = Machine::new(OLD);
    machine.fail();
    let mut test = built(NIXOS, &machine).await;
    test.switch_to(NEW).await;
    let stages = test.ended(NEW).await;
    let failed = Stage::Done(Err(format!("activation failed: {LINES}")));
    assert_eq!(stages, [Stage::Fetching, Stage::Switching, failed]);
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
    let reverted = Stage::Done(Err(
        "not confirmed within the trial's period; reverted".into()
    ));
    assert_eq!(stages, [Stage::Fetching, Stage::Switching, reverted]);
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
        let bootspec = serde_json::json!({ "org.nixos.bootspec.v1": {
            "kernel": format!("/nix/store/{kernel}/bzImage"),
            "initrd": "/nix/store/b-initrd/initrd",
            "kernelParams": ["console=ttyS0"],
        } });
        std::fs::write(toplevel.join("boot.json"), bootspec.to_string())
            .expect("the bootspec is written");
    }
    test.switch_to(NEW).await;
    let rebooted = {
        let machine = machine.clone();
        move || std::future::ready(machine.state().rebooted())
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
async fn a_system_that_changes_the_kernel_or_a_filesystem_is_booted_into_and_its_counted_boot_confirmed_once_the_log_acknowledges_it()
 {
    let machine = Machine::new(OLD);
    let mut test = rebooting(&machine).await;
    machine.boot();
    test.boot_id("2");
    test.restart(NIXOS);
    let stages = test.ended(NEW).await;
    let rebooting = rebooted_from_the_first_boot();
    assert_eq!(
        stages,
        [
            Stage::Fetching,
            rebooting,
            Stage::Confirming,
            Stage::Done(Ok(()))
        ]
    );
    assert!(machine.confirmed());
    assert_eq!(machine.count(&["start", "locket-confirmed.service"]), 1);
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
async fn a_host_whose_counted_boot_fell_back_sets_its_profile_back_publishes_the_failure_once_and_does_not_reboot_again()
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
        [Stage::Fetching, rebooted_from_the_first_boot(), fell_back]
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(test.switches().await.len(), 3);
    assert_eq!(machine.count(&["systemctl", "reboot"]), 1);
    assert_eq!(machine.systems(), (OLD.to_owned(), OLD.to_owned()));
    let restored = format!("{OLD}/bin/switch-to-configuration");
    let unchecked = [
        "--unit=locket-boot",
        "--setenv=NIXOS_NO_CHECK=1",
        &restored,
        "boot",
    ];
    assert_eq!(machine.count(&unchecked), 1);
    assert!(!machine.confirmed());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_counted_boot_of_the_system_a_host_was_switched_to_in_place_is_confirmed_once_the_log_is_read()
 {
    let machine = Machine::new(NEW);
    machine.boot();
    let mut test = built(NIXOS, &machine).await;
    test.switch_to(NEW).await;
    assert_eq!(
        test.ended(NEW).await,
        [Stage::Fetching, Stage::Done(Ok(()))]
    );
    let confirmed = {
        let machine = machine.clone();
        move || std::future::ready(machine.confirmed())
    };
    once(confirmed, |confirmed| *confirmed).await;
    assert_eq!(machine.count(&["start", "locket-confirmed.service"]), 1);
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
            Stage::Fetching,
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
async fn nix_darwin_fetches_sets_the_profile_activates_and_publishes_the_outcome() {
    let machine = Machine::new(OLD);
    let mut test = built(NIX_DARWIN, &machine).await;
    test.switch_to(NEW).await;
    let stages = test.ended(NEW).await;
    assert_eq!(
        stages,
        [Stage::Fetching, Stage::Switching, Stage::Done(Ok(()))]
    );
    assert_eq!(machine.systems(), (NEW.to_owned(), NEW.to_owned()));
    let observing = |command: &Vec<String>| {
        matches!(
            command
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice(),
            ["readlink", ..] | ["nix-store", ..] | ["launchctl", "print", ..]
        )
    };
    let switched: Vec<String> = machine
        .commands()
        .into_iter()
        .filter(|command| !observing(command))
        .map(|command| command[..2].join(" "))
        .collect();
    assert_eq!(switched, ["nix-env --profile", "launchctl kickstart"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_activation_of_nix_darwin_is_published_with_its_last_lines() {
    let machine = Machine::new(OLD);
    machine.fail();
    let mut test = built(NIX_DARWIN, &machine).await;
    test.switch_to(NEW).await;
    let stages = test.ended(NEW).await;
    let failed = Stage::Done(Err(format!("activation failed: {LINES}")));
    assert_eq!(stages, [Stage::Fetching, Stage::Switching, failed]);
    assert_eq!(machine.count(&["launchctl", "kickstart"]), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn each_built_component_imports_and_exports_exactly_what_its_world_wit_states() {
    worlds(&[NIXOS, NIX_DARWIN].map(|name| (name, source(name)))).await;
}
