//! [`Machine`]: a host's machine, as operated on by `nixos` and `nix-darwin`.
//!
//! The machine runs a system, and its profile names the system it boots. It runs the programs a
//! switch invokes: `readlink` on the system's links, `nix-env` on the profile, systemd's
//! `systemd-run`, `systemctl`, `journalctl` and `systemd-bless-boot` on NixOS, and `launchctl` on
//! the activation job on a Mac. systemd's units are modelled under the names the switch uses; the
//! rollback timer elapses on tokio's clock. Each change is recorded as an [`Op`]. An invocation
//! with operands other than the ones a switch passes exits unsuccessfully, as the real program
//! rejects arguments it does not recognize.

use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::Mutex;
use schema::Name;
use schema::nix::StorePath;
use tokio_util::task::AbortOnDropHandle;

use crate::hosts::Hosts;
use crate::programs::Output;

/// The link to the system a NixOS host runs.
const CURRENT: &str = "/run/current-system";

/// The profile a host boots.
const PROFILE: &str = "/nix/var/nix/profiles/system";

/// The name of the timer and service that revert an unconfirmed switch.
const ROLLBACK: &str = "locket-rollback";

/// The rollback timer.
const TIMER: &str = "locket-rollback.timer";

/// The rollback service.
const REVERT: &str = "locket-rollback.service";

/// The unit an activation runs in.
const ACTIVATION: &str = "locket-switch.service";

/// The unit started after a boot is confirmed.
const CONFIRMED: &str = "locket-confirmed.service";

/// The transient unit that installs a system's boot entry.
const BOOT: &str = "locket-boot";

/// The units that `systemctl` is invoked on.
const UNITS: [&str; 4] = [TIMER, REVERT, ACTIVATION, CONFIRMED];

/// The properties of a unit that `systemctl show` prints.
const SHOWN: &str = "--property=Id,ActiveState,Result,InvocationID";

/// The options that `systemd-run` accepts in addition to `--unit=` and `--on-active=`.
const OPTIONS: [&str; 7] = [
    "--timer-property=RemainAfterElapse=no",
    "--service-type=exec",
    "--quiet",
    "--setenv=NIXOS_NO_CHECK=1",
    "--wait",
    "--pipe",
    "--collect",
];

/// The service target of nix-darwin's activation job.
const JOB: &str = "system/org.nixos.locket-activate";

/// The file that nix-darwin's activation job writes its output to, relative to the host's root.
const OUTPUT: &str = "var/log/locket/activate.log";

/// The last line a failing activation writes.
pub const FAILURE: &str = "error: the unit `sshd.service` failed to start";

/// A change applied to a machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// The profile was set to the system.
    Profile(StorePath),
    /// The system was activated and is now running.
    Activated(StorePath),
    /// The rollback timer was armed to elapse after the duration.
    Armed(Duration),
    /// The rollback timer was stopped before it elapsed.
    Disarmed,
    /// The rollback reverted the machine to the system named by its profile.
    Reverted(StorePath),
    /// A boot entry was installed for the system.
    Installed(StorePath),
    /// The machine was told to reboot.
    Rebooted,
    /// The current boot was confirmed.
    Confirmed,
}

/// The systems a machine runs and boots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    /// The system that is running.
    pub current: StorePath,
    /// The system named by the profile, which the machine boots.
    pub profile: StorePath,
    /// The system being activated, while an activation is running.
    pub activating: Option<StorePath>,
    /// Whether the current boot was confirmed.
    pub confirmed: bool,
    /// The number of times the machine has booted since it was created.
    pub boots: u32,
    /// The id of the current boot, as in Linux's `/proc/sys/kernel/random/boot_id`.
    pub boot_id: String,
}

/// The state of the activation unit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Activation {
    #[default]
    Inactive,
    Running,
    Failed,
}

/// The mutable state of a machine.
#[derive(Debug)]
struct Held {
    state: State,
    activation: Activation,
    /// The system that the activation unit activates.
    activating: StorePath,
    /// Whether an activation waits for [`Machine::finish`].
    holding: bool,
    /// Whether an activation fails and writes [`FAILURE`].
    failing: bool,
    /// The rollback timer, while it is armed.
    timer: Option<AbortOnDropHandle<()>>,
    /// Whether the current boot is counted, that is, booted from an entry not yet marked good.
    counted: bool,
    /// The exit status of the last run of nix-darwin's activation job.
    exited: Option<i32>,
    /// Whether the machine was told to reboot and has not booted since.
    rebooting: bool,
    /// Whether a counted boot fails and falls back to the previously blessed entry.
    failing_boots: bool,
    ops: Vec<Op>,
}

/// A host's machine. Clones share the same state.
#[derive(Clone)]
pub struct Machine {
    host: Name,
    held: Arc<Mutex<Held>>,
    hosts: Weak<Hosts>,
}

impl std::fmt::Debug for Machine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Machine")
            .field("host", &self.host)
            .field("state", &self.state())
            .finish_non_exhaustive()
    }
}

/// Returns the id of the boot numbered `boots`.
fn boot_id(boots: u32) -> String {
    format!("{boots:08x}-0000-4000-8000-000000000000")
}

impl Machine {
    /// Creates the machine of `host`, which runs and boots `system` from an uncounted boot.
    pub(crate) fn new(host: Name, system: StorePath, hosts: Weak<Hosts>) -> Machine {
        let state = State {
            current: system.clone(),
            profile: system.clone(),
            activating: None,
            confirmed: false,
            boots: 1,
            boot_id: boot_id(1),
        };
        let held = Held {
            state,
            activation: Activation::Inactive,
            activating: system,
            holding: false,
            failing: false,
            timer: None,
            counted: false,
            exited: None,
            rebooting: false,
            failing_boots: false,
            ops: Vec::new(),
        };
        Machine {
            host,
            held: Arc::new(Mutex::new(held)),
            hosts,
        }
    }

    /// Returns the machine's state.
    #[must_use]
    pub fn state(&self) -> State {
        let held = self.held.lock();
        State {
            activating: (held.activation == Activation::Running).then(|| held.activating.clone()),
            ..held.state.clone()
        }
    }

    /// Returns each operation that changed the machine, in order. Operations that only read
    /// state are not included.
    #[must_use]
    pub fn ops(&self) -> Vec<Op> {
        self.held.lock().ops.clone()
    }

    /// Pauses each activation started from now on until [`Machine::finish`] is called.
    pub fn hold(&self) {
        self.held.lock().holding = true;
    }

    /// Ends the paused activation, and stops pausing later ones.
    pub fn finish(&self) {
        let mut held = self.held.lock();
        held.holding = false;
        end(&mut held);
    }

    /// Makes each activation from now on fail and write [`FAILURE`].
    pub fn fail(&self) {
        self.held.lock().failing = true;
    }

    /// Boots the system named by the profile from its counted entry, and restarts the host's
    /// kernel. If counted boots fail ([`Machine::fail_boots`]), boots the system that was running
    /// instead.
    pub async fn boot(&self) {
        reboot(&mut self.held.lock());
        self.restart().await;
    }

    /// Makes each counted boot from now on fail. systemd-boot falls back to the previously
    /// blessed entry, and the machine runs the system it was running, with its profile
    /// unchanged.
    pub fn fail_boots(&self) {
        self.held.lock().failing_boots = true;
    }

    /// Stops and starts the host's kernel with the current boot id.
    async fn restart(&self) {
        if let Some(hosts) = self.hosts.upgrade() {
            hosts.reboot(&self.host).await;
        }
    }

    /// Activates `system` as a Mac's `activate` script does, so that the machine runs it.
    pub(crate) fn activated(&self, system: StorePath) {
        let mut held = self.held.lock();
        held.state.current = system.clone();
        held.ops.push(Op::Activated(system));
    }

    /// Boots the system named by the profile from its counted entry if the machine was told to
    /// reboot and has not booted since. Returns whether it booted.
    pub(crate) fn rebooting(&self) -> bool {
        let mut held = self.held.lock();
        let rebooting = std::mem::take(&mut held.rebooting);
        if rebooting {
            reboot(&mut held);
        }
        rebooting
    }

    /// Runs `program` with the arguments `words` on the machine. `root` is the host's root.
    pub(crate) fn run(&self, program: &str, words: &[&str], root: &Path) -> Output {
        let mut held = self.held.lock();
        match (program, words) {
            ("readlink", ["-f", CURRENT, PROFILE]) => {
                Output::ok(format!("{}\n{}\n", held.state.current, held.state.profile))
            }
            ("readlink", ["-m", files @ ..]) => Output::ok(
                files
                    .iter()
                    .map(|file| format!("{}\n", file.replace(CURRENT, &held.state.current.0)))
                    .collect::<String>(),
            ),
            ("nix-env", ["--profile", PROFILE, "--set", system]) => {
                let system = StorePath((*system).to_owned());
                held.state.profile = system.clone();
                held.ops.push(Op::Profile(system));
                Output::ok(String::new())
            }
            ("systemctl", ["show", SHOWN, TIMER, REVERT, ACTIVATION, CONFIRMED]) => {
                Output::ok(shown(&held))
            }
            ("systemctl", ["reset-failed", units @ ..])
                if !units.is_empty() && units.iter().all(|unit| UNITS.contains(unit)) =>
            {
                if units.contains(&ACTIVATION) {
                    held.activation = Activation::Inactive;
                }
                Output::ok(String::new())
            }
            ("systemctl", ["start", REVERT]) => {
                revert(&mut held);
                Output::ok(String::new())
            }
            ("systemctl", ["stop", TIMER]) => match held.timer.take() {
                Some(_) => {
                    held.ops.push(Op::Disarmed);
                    Output::ok(String::new())
                }
                None => Output::failed(&format!("Unit {TIMER} not loaded."), 5),
            },
            ("systemctl", ["start", CONFIRMED]) => {
                held.state.confirmed = true;
                held.ops.push(Op::Confirmed);
                Output::ok(String::new())
            }
            ("systemctl", ["reboot"]) => {
                held.rebooting = true;
                held.ops.push(Op::Rebooted);
                Output::ok(String::new())
            }
            ("systemd-bless-boot", ["status"]) => {
                let assessment = match (held.counted, held.state.confirmed) {
                    (false, _) => "clean",
                    (true, false) => "indeterminate",
                    (true, true) => "good",
                };
                Output::ok(format!("{assessment}\n"))
            }
            ("systemd-run", _) => self.transient(&mut held, words),
            ("journalctl", [matched, ..]) if matched.starts_with("_SYSTEMD_INVOCATION_ID=") => {
                match held.failing {
                    true => Output::ok(format!("{FAILURE}\n")),
                    false => Output::ok(String::new()),
                }
            }
            ("launchctl", ["kickstart", JOB]) => {
                if held.failing {
                    let file = root.join(OUTPUT);
                    if let Some(directory) = file.parent() {
                        std::fs::create_dir_all(directory).expect("the job's directory");
                    }
                    std::fs::write(file, format!("{FAILURE}\n")).expect("the job's output");
                    held.exited = Some(1);
                } else {
                    let profile = held.state.profile.clone();
                    held.state.current = profile.clone();
                    held.ops.push(Op::Activated(profile));
                    held.exited = Some(0);
                }
                Output::ok(String::new())
            }
            ("launchctl", ["print", JOB]) => {
                let code = held
                    .exited
                    .map_or("(never exited)".to_owned(), |code| code.to_string());
                Output::ok(format!(
                    "{JOB} = {{\n\tstate = not running\n\tlast exit code = {code}\n}}\n"
                ))
            }
            _ => Output::failed("no such program", 127),
        }
    }

    /// Runs `systemd-run` with `words`, which starts the rollback timer, an activation, or the
    /// installation of a boot entry.
    fn transient(&self, held: &mut Held, words: &[&str]) -> Output {
        let refused = || Output::failed("systemd-run: an invocation not modelled", 1);
        let [options @ .., switch, action] = words else {
            return refused();
        };
        let known = |option: &&str| {
            OPTIONS.contains(option)
                || option.starts_with("--unit=")
                || option.starts_with("--on-active=")
        };
        if !options.iter().all(known) {
            return refused();
        }
        let Some(unit) = options.iter().find_map(|word| word.strip_prefix("--unit=")) else {
            return refused();
        };
        let after = options
            .iter()
            .find_map(|word| word.strip_prefix("--on-active="));
        let system =
            switch
                .strip_suffix("/bin/switch-to-configuration")
                .map(|system| match system {
                    PROFILE => held.state.profile.clone(),
                    system => StorePath(system.to_owned()),
                });
        let Some(system) = system else {
            return refused();
        };
        if *action != if unit == BOOT { "boot" } else { "test" } {
            return refused();
        }
        match (unit, after) {
            (ROLLBACK, Some(seconds)) => {
                let Ok(seconds) = seconds.parse() else {
                    return refused();
                };
                let period = Duration::from_secs(seconds);
                let elapsing = Arc::downgrade(&self.held);
                let timer = tokio::spawn(async move {
                    tokio::time::sleep(period).await;
                    if let Some(held) = elapsing.upgrade() {
                        let mut held = held.lock();
                        held.timer = None;
                        revert(&mut held);
                    }
                });
                held.timer = Some(AbortOnDropHandle::new(timer));
                held.ops.push(Op::Armed(period));
            }
            (BOOT, None) => held.ops.push(Op::Installed(system)),
            (_, Some(_)) => return refused(),
            (_, None) => {
                held.activation = Activation::Running;
                held.activating = system;
                if !held.holding {
                    end(held);
                }
            }
        }
        Output::ok(String::new())
    }
}

/// Reverts `held` to the system named by its profile, as the rollback service does. The timer
/// stays armed until it elapses or is stopped.
fn revert(held: &mut Held) {
    let profile = held.state.profile.clone();
    held.state.current = profile.clone();
    held.ops.push(Op::Reverted(profile));
}

/// Ends the running activation. The machine then runs the activated system, unless activations
/// are set to fail, in which case the activation is marked failed.
fn end(held: &mut Held) {
    if held.activation != Activation::Running {
        return;
    }
    if held.failing {
        held.activation = Activation::Failed;
        return;
    }
    let system = held.activating.clone();
    held.state.current = system.clone();
    held.activation = Activation::Inactive;
    held.ops.push(Op::Activated(system));
}

/// Boots `held` into the system named by its profile from its counted entry. If counted boots
/// fail, boots the system that was running from the previously blessed entry instead.
fn reboot(held: &mut Held) {
    if held.failing_boots {
        booted(held, false);
        return;
    }
    held.state.current = held.state.profile.clone();
    booted(held, true);
}

/// Starts a boot of `held`, counted if `counted` is true, with no transient units.
fn booted(held: &mut Held, counted: bool) {
    held.timer = None;
    held.activation = Activation::Inactive;
    held.counted = counted;
    held.state.confirmed = false;
    held.state.boots += 1;
    held.state.boot_id = boot_id(held.state.boots);
}

/// Returns the output of `systemctl show` for the rollback units, the activation unit and the
/// unit that confirms a counted boot.
fn shown(held: &Held) -> String {
    let timer = if held.timer.is_some() {
        "active"
    } else {
        "inactive"
    };
    let (activation, result, invocation) = match held.activation {
        Activation::Inactive => ("inactive", "success", ""),
        Activation::Running => ("activating", "success", "1"),
        Activation::Failed => ("failed", "exit-code", "1"),
    };
    let confirmed = if held.state.confirmed {
        "active"
    } else {
        "inactive"
    };
    [
        format!("Id={TIMER}\nActiveState={timer}\nResult=success\nInvocationID=\n"),
        format!("Id={REVERT}\nActiveState=inactive\nResult=success\nInvocationID=\n"),
        format!(
            "Id={ACTIVATION}\nActiveState={activation}\nResult={result}\nInvocationID={invocation}\n"
        ),
        format!("Id={CONFIRMED}\nActiveState={confirmed}\nResult=success\nInvocationID=\n"),
    ]
    .join("\n")
}
