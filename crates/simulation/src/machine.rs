//! [`Machine`]: a host's machine, as operated on by `nixos` and `nix-darwin`.
//!
//! The machine runs a system, and its profile names the system it boots. It runs the programs a
//! switch invokes: `readlink` on the system's links, `nix-env` on the profile, systemd's
//! `systemd-run`, `systemctl` and `systemd-bless-boot` on NixOS, and `launchctl` on the
//! activation job on a Mac. systemd's units are modelled under the names the switch uses; the
//! rollback timer elapses on tokio's clock. A counted boot is blessed once the file that confirms
//! it exists. A boot empties `/run`, and on NixOS each path the host's profile does not persist.
//! Each change is recorded as an [`Op`]. An
//! invocation with operands other than the ones a switch passes exits unsuccessfully, as the real
//! program rejects arguments it does not recognize, and `systemd-run` refuses a transient unit
//! whose name is loaded, as systemd does: the rollback's timer while it is armed, and the
//! activation while it runs, or after it failed until its failure is reset.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::Mutex;
use schema::Name;
use schema::nix::StorePath;
use tokio_util::task::AbortOnDropHandle;
use wasmtime_wasi::HostWallClock as _;

use crate::clock::Paused;
use crate::error::Result;
use crate::hosts::Hosts;
use crate::programs::Output;

/// The link to the system a NixOS host runs.
const CURRENT: &str = "/run/current-system";

/// The profile a host boots.
const PROFILE: &str = "/nix/var/nix/profiles/system";

/// The name of the timer and service that revert an unconfirmed switch.
const ROLLBACK: &str = "locket-rollback";

/// The name of the transient unit an activation runs in.
const SWITCH: &str = "locket-switch";

/// The rollback timer.
const TIMER: &str = "locket-rollback.timer";

/// The rollback service.
const REVERT: &str = "locket-rollback.service";

/// The unit an activation runs in.
const ACTIVATION: &str = "locket-switch.service";

/// The file whose existence confirms the current boot, relative to the host's root.
const CONFIRMED: &str = "run/locket/confirmed";

/// The directory of files that a boot does not keep, relative to the host's root: a memory
/// filesystem on NixOS, and a directory a Mac clears at boot.
const RUN: &str = "run";

/// The paths below a NixOS host's root that a boot keeps, as `nixosModules.host` configures them:
/// the ESP, the disk's `persist` partition, what binds from it (`/nix`, `/etc/machine-id`), and
/// each path of `environment.persistence."/persist"`. The root is a memory filesystem, so a boot
/// empties every other path; `/tmp` is persisted but emptied at each boot.
const PERSISTED: [&str; 10] = [
    "boot",
    "persist",
    "nix",
    "etc/machine-id",
    "var/lib/nixos",
    "var/lib/systemd",
    "var/log",
    "var/lib/locket",
    "var/cache/locket",
    "var/lib/hjem",
];

/// The transient unit that installs a system's boot entry.
const BOOT: &str = "locket-boot";

/// The units that `systemctl` is invoked on.
const UNITS: [&str; 3] = [TIMER, REVERT, ACTIVATION];

/// The properties of a unit that `systemctl show` prints.
const SHOWN: &str = "--property=Id,ActiveState,Result";

/// The directory to which a transient unit writes its output, relative to the host's root.
const LOGS: &str = "var/log/locket";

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

/// The file in [`LOGS`] that nix-darwin's activation job writes its output to.
const OUTPUT: &str = "activate.log";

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
    /// Whether the current boot is confirmed: the file that confirms it exists.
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

/// The failure of a unit of the machine, as its journal keeps it.
#[derive(Debug)]
struct UnitFailure {
    unit: String,
    /// systemd's word for why.
    result: String,
    /// What the run that failed wrote.
    lines: String,
}

/// The mutable state of a machine.
#[derive(Debug)]
struct Inner {
    state: State,
    activation: Activation,
    /// The system that the activation unit activates.
    activating: StorePath,
    /// The file to which the activation unit writes its output.
    log: Option<PathBuf>,
    /// The host's root, below which its files are.
    root: PathBuf,
    /// Whether an activation waits for [`Machine::finish`].
    holding: bool,
    /// Whether an activation fails and writes [`FAILURE`].
    failing: bool,
    /// The rollback timer, while it is armed.
    timer: Option<AbortOnDropHandle<()>>,
    /// Whether the current boot is counted, that is, booted from an entry not yet marked good.
    counted: bool,
    /// The exit status of the last run of nix-darwin's activation job.
    exited: Option<u8>,
    /// Whether the machine was told to reboot and has not booted since.
    rebooting: bool,
    /// Whether a counted boot fails and falls back to the previously blessed entry.
    failing_boots: bool,
    /// Whether the machine runs NixOS, whose root is a memory filesystem.
    nixos: bool,
    /// The clock that times each activation.
    clock: Paused,
    ops: Vec<Op>,
    /// The failures of the machine's units, in order.
    failures: Vec<UnitFailure>,
    /// Each system activated, with the time of the wall clock at which it was activated.
    activations: Vec<(Duration, StorePath)>,
}

/// A host's machine. Clones share the same state.
#[derive(Clone)]
pub struct Machine {
    host: Name,
    inner: Arc<Mutex<Inner>>,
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
    /// Creates the machine of `host`, whose files are below `root`, which runs and boots `system`
    /// from an uncounted boot, NixOS if `nixos` is true and macOS otherwise, and times each
    /// activation by `clock`.
    pub(crate) fn new(
        host: Name,
        (system, nixos): (StorePath, bool),
        root: PathBuf,
        clock: Paused,
        hosts: Weak<Hosts>,
    ) -> Machine {
        let state = State {
            current: system.clone(),
            profile: system.clone(),
            activating: None,
            confirmed: false,
            boots: 1,
            boot_id: boot_id(1),
        };
        let inner = Inner {
            state,
            activation: Activation::Inactive,
            activating: system,
            log: None,
            root,
            holding: false,
            failing: false,
            timer: None,
            counted: false,
            exited: None,
            rebooting: false,
            failing_boots: false,
            nixos,
            clock,
            ops: Vec::new(),
            failures: Vec::new(),
            activations: Vec::new(),
        };
        Machine {
            host,
            inner: Arc::new(Mutex::new(inner)),
            hosts,
        }
    }

    /// Returns the machine's state.
    #[must_use]
    pub fn state(&self) -> State {
        let inner = self.inner.lock();
        State {
            activating: (inner.activation == Activation::Running).then(|| inner.activating.clone()),
            confirmed: inner.root.join(CONFIRMED).exists(),
            ..inner.state.clone()
        }
    }

    /// Fails `unit` once, with systemd's word `result`, after it wrote `lines`.
    pub fn fail_unit(&self, unit: &str, result: &str, lines: &str) {
        self.inner.lock().failures.push(UnitFailure {
            unit: unit.to_owned(),
            result: result.to_owned(),
            lines: lines.to_owned(),
        });
    }

    /// Returns whether the rollback timer is armed, as it is while a switch in place awaits its
    /// confirmation.
    #[must_use]
    pub fn armed(&self) -> bool {
        self.inner.lock().timer.is_some()
    }

    /// Returns each operation that changed the machine, in order. Operations that only read
    /// state are not included.
    #[must_use]
    pub fn ops(&self) -> Vec<Op> {
        self.inner.lock().ops.clone()
    }

    /// Returns each system activated, in order, with the time of the wall clock at which it was
    /// activated.
    pub(crate) fn activations(&self) -> Vec<(Duration, StorePath)> {
        self.inner.lock().activations.clone()
    }

    /// Pauses each activation started from now on until [`Machine::finish`] is called.
    pub fn hold(&self) {
        self.inner.lock().holding = true;
    }

    /// Ends the paused activation, and stops pausing later ones.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Files`](crate::Error::Files) if the output of a failing activation cannot
    /// be written.
    pub fn finish(&self) -> Result<()> {
        let mut inner = self.inner.lock();
        inner.holding = false;
        Ok(end(&mut inner)?)
    }

    /// Makes each activation from now on fail and write [`FAILURE`].
    pub fn fail(&self) {
        self.inner.lock().failing = true;
    }

    /// Makes each activation from now on succeed, as before [`Machine::fail`].
    pub fn succeed(&self) {
        self.inner.lock().failing = false;
    }

    /// Stops the host's kernel, boots the system named by the profile from its counted entry, and
    /// starts the kernel again. If counted boots fail ([`Machine::fail_boots`]), boots the system
    /// that was running instead. The boot empties `/run`, and on NixOS each path the host's
    /// profile does not persist.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Files`](crate::Error::Files) if a file cannot be removed, and the errors
    /// of [`Hosts::start`].
    pub async fn boot(&self) -> Result<()> {
        let hosts = self.hosts.upgrade();
        if let Some(hosts) = &hosts {
            hosts.stop(&self.host).await;
        }
        reboot(&mut self.inner.lock())?;
        self.empty()?;
        match &hosts {
            Some(hosts) => hosts.start(&self.host).await,
            None => Ok(()),
        }
    }

    /// Empties the files a boot does not keep: `/run`, and on NixOS each path below the root
    /// that [`PERSISTED`] does not name.
    ///
    /// # Errors
    ///
    /// Returns the error of a file that cannot be removed.
    pub(crate) fn empty(&self) -> io::Result<()> {
        let (root, nixos) = {
            let inner = self.inner.lock();
            (inner.root.clone(), inner.nixos)
        };
        if nixos {
            emptied(&root, Path::new(""))
        } else {
            removed(&root.join(RUN))
        }
    }

    /// Makes each counted boot from now on fail. systemd-boot falls back to the previously
    /// blessed entry, and the machine runs the system it was running, with its profile
    /// unchanged.
    pub fn fail_boots(&self) {
        self.inner.lock().failing_boots = true;
    }

    /// Boots the system named by the profile from its counted entry if the machine was told to
    /// reboot and has not booted since. Returns whether it booted.
    ///
    /// # Errors
    ///
    /// Returns the error of a file that cannot be removed.
    pub(crate) fn rebooting(&self) -> io::Result<bool> {
        let mut inner = self.inner.lock();
        let rebooting = std::mem::take(&mut inner.rebooting);
        if rebooting {
            reboot(&mut inner)?;
        }
        Ok(rebooting)
    }

    /// Runs `program` with the arguments `words` on the machine. `root` is the host's root.
    ///
    /// # Errors
    ///
    /// Returns the error of a file that cannot be written.
    pub(crate) fn run(&self, program: &str, words: &[&str], root: &Path) -> io::Result<Output> {
        let mut inner = self.inner.lock();
        Ok(match (program, words) {
            ("readlink", ["-f", CURRENT, PROFILE]) => Output::ok(format!(
                "{}\n{}\n",
                inner.state.current, inner.state.profile
            )),
            ("readlink", ["-m", files @ ..]) => Output::ok(
                files
                    .iter()
                    .map(|file| {
                        format!("{}\n", file.replace(CURRENT, inner.state.current.as_str()))
                    })
                    .collect::<String>(),
            ),
            ("readlink", links) => {
                let mut read = String::new();
                for link in links {
                    let leads = fs_err::read_link(root.join(link.trim_start_matches('/')))?;
                    read.push_str(&format!("{}\n", leads.display()));
                }
                Output::ok(read)
            }
            ("nix-env", ["--profile", PROFILE, "--set", system]) => {
                let Ok(system) = system.parse::<StorePath>() else {
                    let message = format!("error: path '{system}' is not in the Nix store");
                    return Ok(Output::failed(&message, 1));
                };
                inner.state.profile = system.clone();
                inner.ops.push(Op::Profile(system));
                Output::ok(String::new())
            }
            ("systemctl", ["show", SHOWN, TIMER, REVERT, ACTIVATION]) => Output::ok(shown(&inner)),
            ("systemctl", ["reset-failed", units @ ..])
                if !units.is_empty() && units.iter().all(|unit| UNITS.contains(unit)) =>
            {
                if units.contains(&ACTIVATION) {
                    inner.activation = Activation::Inactive;
                }
                Output::ok(String::new())
            }
            ("systemctl", ["start", REVERT]) => {
                revert(&mut inner);
                Output::ok(String::new())
            }
            ("systemctl", ["stop", TIMER]) => match inner.timer.take() {
                Some(_) => {
                    inner.ops.push(Op::Disarmed);
                    Output::ok(String::new())
                }
                None => Output::failed(&format!("Unit {TIMER} not loaded."), 5),
            },
            ("systemctl", ["reboot"]) => {
                inner.rebooting = true;
                inner.ops.push(Op::Rebooted);
                Output::ok(String::new())
            }
            ("systemd-bless-boot", ["status"]) => {
                let confirmed = root.join(CONFIRMED).exists();
                let assessment = match (inner.counted, confirmed) {
                    (false, _) => "clean",
                    (true, false) => "indeterminate",
                    (true, true) => "good",
                };
                Output::ok(format!("{assessment}\n"))
            }
            ("systemd-run", _) => self.transient(&mut inner, words)?,
            ("journalctl", words) => journal(&inner.failures, words),
            ("launchctl", ["kickstart", JOB]) => {
                if inner.failing {
                    written(&root.join(LOGS).join(OUTPUT))?;
                    inner.exited = Some(1);
                } else {
                    let profile = inner.state.profile.clone();
                    inner.state.current = profile.clone();
                    activated(&mut inner, profile);
                    inner.exited = Some(0);
                }
                Output::ok(String::new())
            }
            ("launchctl", ["print", JOB]) => {
                let code = inner
                    .exited
                    .map_or("(never exited)".to_owned(), |code| code.to_string());
                Output::ok(format!(
                    "{JOB} = {{\n\tstate = not running\n\tlast exit code = {code}\n}}\n"
                ))
            }
            (program, words) => {
                let error = format!("error: not modelled: {program} {}", words.join(" "));
                Output::failed(&error, 127)
            }
        })
    }

    /// Runs `systemd-run` with `words`, which starts the rollback timer, an activation, or the
    /// installation of a boot entry, and refuses a unit whose name is loaded. An activation
    /// writes its output to the file in [`LOGS`] named after its unit where its options name that
    /// file for both its standard output and its standard error.
    ///
    /// # Errors
    ///
    /// Returns the error of a file that cannot be written.
    fn transient(&self, inner: &mut Inner, words: &[&str]) -> io::Result<Output> {
        let refused = || {
            let error = format!("error: not modelled: systemd-run {}", words.join(" "));
            Ok(Output::failed(&error, 1))
        };
        let [options @ .., switch, action] = words else {
            return refused();
        };
        let known = |option: &&str| {
            OPTIONS.contains(option)
                || option.starts_with("--unit=")
                || option.starts_with("--on-active=")
                || output(option).iter().any(Option::is_some)
        };
        if !options.iter().all(known) {
            return refused();
        }
        let Some(unit) = options.iter().find_map(|word| word.strip_prefix("--unit=")) else {
            return refused();
        };
        let logs = options.iter().map(|option| output(option));
        let [stdout, stderr] = logs.fold([None, None], |files, named| {
            [files[0].or(named[0]), files[1].or(named[1])]
        });
        let named = format!("{LOGS}/{unit}.log");
        let logged = [stdout, stderr] == [Some(named.as_str()); 2];
        let log = logged.then(|| inner.root.join(&named));
        let after = options
            .iter()
            .find_map(|word| word.strip_prefix("--on-active="));
        let system = switch
            .strip_suffix("/bin/switch-to-configuration")
            .and_then(|system| match system {
                PROFILE => Some(inner.state.profile.clone()),
                system => system.parse().ok(),
            });
        let Some(system) = system else {
            return refused();
        };
        if *action != if unit == BOOT { "boot" } else { "test" } {
            return refused();
        }
        let loaded = match unit {
            ROLLBACK => inner.timer.is_some(),
            SWITCH => inner.activation != Activation::Inactive,
            _ => false,
        };
        if loaded {
            let message = format!(
                "Failed to start transient unit: Unit {unit} was already loaded or has a fragment file."
            );
            return Ok(Output::failed(&message, 1));
        }
        match (unit, after) {
            (ROLLBACK, Some(seconds)) => {
                let Ok(seconds) = seconds.parse() else {
                    return refused();
                };
                let period = Duration::from_secs(seconds);
                let elapsing = Arc::downgrade(&self.inner);
                let timer = tokio::spawn(async move {
                    tokio::time::sleep(period).await;
                    if let Some(inner) = elapsing.upgrade() {
                        let mut inner = inner.lock();
                        inner.timer = None;
                        revert(&mut inner);
                    }
                });
                inner.timer = Some(AbortOnDropHandle::new(timer));
                inner.ops.push(Op::Armed(period));
            }
            (BOOT, None) => inner.ops.push(Op::Installed(system)),
            (SWITCH, None) => {
                inner.activation = Activation::Running;
                inner.activating = system;
                inner.log = log;
                if !inner.holding {
                    end(inner)?;
                }
            }
            _ => return refused(),
        }
        Ok(Output::ok(String::new()))
    }
}

/// Prints what `journalctl` does of `failures`, the failures of the machine's units in order: the
/// lines of one run, where `words` select a run, and otherwise systemd's records of the failures
/// after the cursor, which is a failure's place, or of them all.
fn journal(failures: &[UnitFailure], words: &[&str]) -> Output {
    let value = |name: &str| words.iter().find_map(|word| word.strip_prefix(name));
    if let Some(run) = value("_SYSTEMD_INVOCATION_ID=") {
        let failure = run.parse().ok().and_then(|at: usize| failures.get(at));
        return Output::ok(failure.map_or_else(String::new, |failure| failure.lines.clone()));
    }
    let after = value("--after-cursor=").map(|cursor| cursor.parse::<usize>());
    let from = match after {
        Some(Ok(at)) => at + 1,
        Some(Err(_)) => return Output::failed("Failed to seek to cursor: Invalid argument", 1),
        None => 0,
    };
    let records = failures.iter().enumerate().skip(from).map(|(at, failure)| {
        let record = serde_json::json!({
            "__CURSOR": at.to_string(),
            "UNIT": failure.unit,
            "UNIT_RESULT": failure.result,
            "INVOCATION_ID": at.to_string(),
        });
        format!("{record}\n")
    });
    Output::ok(records.collect::<String>())
}

/// Reverts `inner` to the system named by its profile, as the rollback service does. The timer
/// stays armed until it elapses or is stopped.
fn revert(inner: &mut Inner) {
    let profile = inner.state.profile.clone();
    inner.state.current = profile.clone();
    inner.ops.push(Op::Reverted(profile));
}

/// Ends the running activation. The machine then runs the activated system, unless activations
/// are set to fail, in which case the activation is marked failed.
///
/// # Errors
///
/// Returns the error of an activation's output that cannot be written.
fn end(inner: &mut Inner) -> io::Result<()> {
    if inner.activation != Activation::Running {
        return Ok(());
    }
    if inner.failing {
        inner.activation = Activation::Failed;
        return inner.log.as_deref().map_or(Ok(()), written);
    }
    let system = inner.activating.clone();
    inner.state.current = system.clone();
    inner.activation = Activation::Inactive;
    activated(inner, system);
    Ok(())
}

/// Records that `inner` activated `system`, now.
fn activated(inner: &mut Inner, system: StorePath) {
    let now = inner.clock.now();
    inner.activations.push((now, system.clone()));
    inner.ops.push(Op::Activated(system));
}

/// Boots `inner` into the system named by its profile from its counted entry. If counted boots
/// fail, boots the system that was running from the previously blessed entry instead.
///
/// # Errors
///
/// Returns the errors of [`booted`].
fn reboot(inner: &mut Inner) -> io::Result<()> {
    if inner.failing_boots {
        return booted(inner, false);
    }
    inner.state.current = inner.state.profile.clone();
    booted(inner, true)
}

/// Starts a boot of `inner`, counted if `counted` is true, with no transient units and no file
/// that confirms it.
///
/// # Errors
///
/// Returns the error of a file that cannot be removed.
fn booted(inner: &mut Inner, counted: bool) -> io::Result<()> {
    inner.timer = None;
    inner.activation = Activation::Inactive;
    inner.counted = counted;
    removed(&inner.root.join(CONFIRMED))?;
    inner.state.boots += 1;
    inner.state.boot_id = boot_id(inner.state.boots);
    Ok(())
}

/// Removes each path below `root.join(below)` that [`PERSISTED`] does not name, keeping each
/// directory that contains a path it names.
///
/// # Errors
///
/// Returns the error of a file that cannot be removed.
fn emptied(root: &Path, below: &Path) -> io::Result<()> {
    let Ok(entries) = std::fs::read_dir(root.join(below)) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = below.join(entry.file_name());
        let kept = PERSISTED.iter().map(Path::new);
        if kept.clone().any(|kept| path.starts_with(kept)) {
            continue;
        }
        if kept.into_iter().any(|kept| kept.starts_with(&path)) {
            emptied(root, &path)?;
        } else {
            removed(&root.join(path))?;
        }
    }
    Ok(())
}

/// Removes the file or directory `path`, if it exists.
///
/// # Errors
///
/// Returns the error if it exists and cannot be removed.
fn removed(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs_err::remove_dir_all(path),
        Ok(_) => fs_err::remove_file(path),
        Err(_) => Ok(()),
    }
}

/// Returns the output of `systemctl show` for the rollback units and the activation unit.
fn shown(inner: &Inner) -> String {
    let timer = if inner.timer.is_some() {
        "active"
    } else {
        "inactive"
    };
    let (activation, result) = match inner.activation {
        Activation::Inactive => ("inactive", "success"),
        Activation::Running => ("activating", "success"),
        Activation::Failed => ("failed", "exit-code"),
    };
    [
        format!("Id={TIMER}\nActiveState={timer}\nResult=success\n"),
        format!("Id={REVERT}\nActiveState=inactive\nResult=success\n"),
        format!("Id={ACTIVATION}\nActiveState={activation}\nResult={result}\n"),
    ]
    .join("\n")
}

/// Returns the files that the `systemd-run` option `option` names for a unit's standard output
/// and its standard error, relative to the root, each where it names one.
fn output(option: &str) -> [Option<&str>; 2] {
    ["StandardOutput", "StandardError"].map(|stream| {
        option
            .strip_prefix("--property=")
            .and_then(|property| property.strip_prefix(stream))
            .and_then(|property| property.strip_prefix("=truncate:/"))
    })
}

/// Writes [`FAILURE`] as the last line of the file `log`, as a failing activation does.
///
/// # Errors
///
/// Returns the error of the file.
fn written(log: &Path) -> io::Result<()> {
    if let Some(directory) = log.parent() {
        fs_err::create_dir_all(directory)?;
    }
    fs_err::write(log, format!("{FAILURE}\n"))
}
