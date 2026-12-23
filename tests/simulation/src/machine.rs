//! [`Machine`]: a host's machine, as operated on by `nixos` and `nix-darwin`.
//!
//! The machine runs a system, and its profile names the system it boots. It runs the programs a
//! switch invokes: `readlink` on the system's links, `nix-env` on the profile, systemd's
//! `systemd-run` and `systemctl` on NixOS, and `launchctl` on the
//! activation job on a Mac. systemd's units are modelled under the names the switch uses; the
//! rollback timer elapses on tokio's clock. A boot empties `/run`, and on NixOS each path the host's
//! profile does not persist.
//!
//! A NixOS machine boots as systemd-boot does: the newest entry that has a try left or is marked
//! good. The entry of a system is counted for one boot, and marked good once the file that confirms the
//! boot exists. If the file does not exist after `CHECK`, the machine boots again. The menu has an
//! entry for each of the newest generations of the profile, `ENTRIES` of them, whichever of them
//! the machine booted.
//!
//! Each change is recorded as an [`Op`]. An
//! invocation with operands other than the ones a switch passes exits unsuccessfully, as the real
//! program rejects arguments it does not recognize, and `systemd-run` refuses a transient unit
//! whose name is loaded, as systemd does: the rollback's timer while it is armed, and the
//! activation while it runs, or after it failed until its failure is reset.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::Mutex;
use schema::Name;
use schema::nix::StorePath;
use schema::service::{MESSAGE, STARTED};
use tokio_util::task::AbortOnDropHandle;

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

/// How long the host's check of a counted boot waits for its confirmation: `confirm-timeout`'s default.
const CHECK: Duration = Duration::from_secs(600);

/// The number of generations that the boot menu has an entry of: `nixosModules.host`'s
/// `configurationLimit`.
const ENTRIES: usize = 4;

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

/// The service that waits for the confirmation of a counted boot.
const CHECKING: &str = "locket-boot-check.service";

/// The units that `systemctl` is invoked on.
const UNITS: [&str; 3] = [TIMER, REVERT, ACTIVATION];

/// The properties of a unit that `systemctl show` prints.
const SHOWN: &str = "--property=Id,ActiveState,Result";

/// The directory to which a transient unit writes its output, relative to the host's root.
const LOGS: &str = "var/log/locket";

/// The options that `systemd-run` accepts in addition to `--unit=`, `--on-active=` and the limit of
/// an activation, which every simulated one ends within.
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

/// How long launchd takes to start nix-darwin's activation job.
const STARTS: Duration = Duration::from_secs(1);

/// How long nix-darwin's activation job runs.
const RUNS: Duration = Duration::from_secs(20);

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

/// What systemd says of a unit of the machine, as its journal keeps it.
#[derive(Debug)]
struct Entry {
    unit: String,
    said: Said,
}

/// What systemd says of a unit.
#[derive(Debug)]
enum Said {
    /// It failed: systemd's word for why, and what the run that failed wrote.
    Failed(String, String),
    /// It started.
    Started,
    /// Its start was skipped, as a condition of it is not met.
    Skipped,
}

/// What launchd says of nix-darwin's activation job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Job {
    /// It does not run. Its last run since the boot, if there was one, exited with this status.
    Ended(Option<u8>),
    /// Its process is there, and is not the job's program yet, for [`STARTS`].
    Starting,
    /// It runs, for [`RUNS`].
    Running,
}

/// What systemd-boot's count says of a boot entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    /// It has one try left.
    Untried,
    /// Its one try is used, and its boot was not confirmed.
    Tried,
    /// A boot of it was confirmed.
    Good,
}

/// The mutable state of a machine.
#[derive(Debug)]
struct Inner {
    host: Name,
    hosts: Weak<Hosts>,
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
    /// The boot entries, by generation, each the system it boots and its mark.
    entries: BTreeMap<u32, (StorePath, Mark)>,
    /// The generation of the current boot's entry if that is counted, that is, was not marked good
    /// when it booted.
    counted: Option<u32>,
    /// The check of the current boot, until it is confirmed.
    check: Option<AbortOnDropHandle<()>>,
    /// nix-darwin's activation job, and its run while there is one.
    job: Job,
    run: Option<AbortOnDropHandle<()>>,
    /// Whether the machine was told to reboot and has not booted since.
    rebooting: bool,
    /// Whether the first boot of the newest entry fails, and falls back to the entry before.
    failing_boots: bool,
    /// Whether the machine runs NixOS, whose root is a memory filesystem.
    nixos: bool,
    /// The clock that times each activation.
    clock: Paused,
    ops: Vec<Op>,
    /// What systemd says of the machine's units, in order.
    journal: Vec<Entry>,
    /// Each system activated, with the time of the wall clock at which it was activated.
    activations: Vec<(Duration, StorePath)>,
}

/// A host's machine. Clones share the same state.
#[derive(Clone)]
pub struct Machine {
    host: Name,
    hosts: Weak<Hosts>,
    inner: Arc<Mutex<Inner>>,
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
            host: host.clone(),
            hosts: hosts.clone(),
            state,
            entries: [(1, (system.clone(), Mark::Good))].into(),
            activation: Activation::Inactive,
            activating: system,
            log: None,
            root,
            holding: false,
            failing: false,
            timer: None,
            counted: None,
            check: None,
            job: Job::Ended(None),
            run: None,
            rebooting: false,
            failing_boots: false,
            nixos,
            clock,
            ops: Vec::new(),
            journal: Vec::new(),
            activations: Vec::new(),
        };
        Machine {
            host,
            hosts,
            inner: Arc::new(Mutex::new(inner)),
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

    /// Returns whether the machine boots the system that runs until another is installed, whenever its
    /// power goes: a boot of it was confirmed. A Mac always does.
    #[must_use]
    pub fn settled(&self) -> bool {
        let inner = self.inner.lock();
        let mut entries = inner.entries.iter().rev();
        let runs = entries.find(|(_, (system, _))| *system == inner.state.current);
        !inner.nixos
            || runs.is_some_and(|(entry, (_, mark))| {
                let confirmed = || inner.root.join(CONFIRMED).exists();
                *mark == Mark::Good || inner.counted == Some(*entry) && confirmed()
            })
    }

    /// Fails `unit` once, with systemd's word `result`, after it wrote `lines`.
    pub fn fail_unit(&self, unit: &str, result: &str, lines: &str) {
        self.inner.lock().journal.push(Entry {
            unit: unit.to_owned(),
            said: Said::Failed(result.to_owned(), lines.to_owned()),
        });
    }

    /// Starts `unit`, or skips it where its conditions are not `met`.
    pub fn start_unit(&self, unit: &str, met: bool) {
        self.inner.lock().journal.push(Entry {
            unit: unit.to_owned(),
            said: if met { Said::Started } else { Said::Skipped },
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

    /// Stops the host's kernel, boots the machine (`Machine::restart`), and starts the kernel again.
    /// The boot empties `/run`, and on NixOS each path the host's profile does not persist.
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
        self.restart()?;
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

    /// Makes the first boot of each entry installed from now on fail. systemd-boot falls back to the
    /// entry before, with the machine's profile unchanged.
    pub fn fail_boots(&self) {
        self.inner.lock().failing_boots = true;
    }

    /// Boots the machine if it was told to reboot and has not booted since. Returns whether it booted.
    ///
    /// # Errors
    ///
    /// Returns the error of a file that cannot be removed.
    pub(crate) fn rebooting(&self) -> io::Result<bool> {
        let rebooting = std::mem::take(&mut self.inner.lock().rebooting);
        if rebooting {
            self.restart()?;
        }
        Ok(rebooting)
    }

    /// Boots the machine: a Mac into the system that its profile names, and NixOS from the entry that
    /// systemd-boot picks, whose check starts if the boot is counted.
    ///
    /// # Errors
    ///
    /// Returns the error of a file that cannot be removed.
    fn restart(&self) -> io::Result<()> {
        let mut inner = self.inner.lock();
        booted(&mut inner)?;
        inner.check = inner.counted.is_some().then(|| {
            let machine = self.clone();
            AbortOnDropHandle::new(tokio::spawn(async move { machine.check().await }))
        });
        Ok(())
    }

    /// Reboots the machine, as `locket-boot-check.service` does, unless its boot is confirmed within
    /// [`CHECK`]. A machine whose kernel is stopped is off, and is checked once it is on again.
    async fn check(self) {
        loop {
            tokio::time::sleep(CHECK).await;
            let Some(hosts) = self.hosts.upgrade() else {
                return;
            };
            if self.state().confirmed {
                return;
            }
            if hosts.kernel(&self.host).is_some() {
                // The restart ends this task at its next await, of which there is none.
                if self.restart().is_ok() {
                    hosts.rebooted(&self.host);
                }
                return;
            }
        }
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
            ("systemctl", ["show", "--property=Job", "--value", CHECKING]) => {
                let runs = inner.counted.is_some() && !root.join(CONFIRMED).exists();
                Output::ok(if runs { "1\n" } else { "\n" })
            }
            // What locket 3.1.0 asks of a boot.
            ("systemd-bless-boot", ["status"]) => {
                let confirmed = root.join(CONFIRMED).exists();
                Output::ok(match (inner.counted, confirmed) {
                    (None, _) => "clean\n",
                    (Some(_), false) => "dirty\n",
                    (Some(_), true) => "good\n",
                })
            }
            ("systemd-run", _) => self.transient(&mut inner, words)?,
            ("journalctl", words) => journal(&inner.journal, words),
            ("launchctl", ["kickstart", JOB]) => {
                if let Job::Ended(_) = inner.job {
                    inner.job = Job::Starting;
                    let run = activate(Arc::downgrade(&self.inner));
                    inner.run = Some(AbortOnDropHandle::new(tokio::spawn(run)));
                }
                Output::ok(String::new())
            }
            ("launchctl", ["print", JOB]) => {
                let (state, exited) = match inner.job {
                    Job::Ended(status) => ("not running", status),
                    Job::Starting => ("xpcproxy\n\tpid = 1", None),
                    Job::Running => ("running\n\tpid = 1", None),
                };
                let exited = exited.map_or("(never exited)".to_owned(), |code| code.to_string());
                Output::ok(format!(
                    "{JOB} = {{\n\tstate = {state}\n\tlast exit code = {exited}\n}}\n"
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
                || option.starts_with("--property=RuntimeMaxSec=")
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
            (BOOT, None) => {
                // The entry of a generation keeps its mark.
                let newest = inner.entries.last_key_value();
                let (newest, (boots, _)) = newest.expect("a machine has an entry");
                if *boots != system {
                    let generation = newest + 1;
                    let entry = (system.clone(), Mark::Untried);
                    inner.entries.insert(generation, entry);
                }
                while inner.entries.len() > ENTRIES {
                    inner.entries.pop_first();
                }
                inner.ops.push(Op::Installed(system));
            }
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

/// Prints what `journalctl` does of `entries`, in order: the lines of one run, where `words` select a
/// run, and otherwise systemd's records with the ids that `words` name, of every unit or the one that
/// they name, from the cursor, which is an entry's place, or after it, or from the first.
fn journal(entries: &[Entry], words: &[&str]) -> Output {
    let value = |name: &str| words.iter().find_map(|word| word.strip_prefix(name));
    if let Some(run) = value("_SYSTEMD_INVOCATION_ID=") {
        let entry = run.parse().ok().and_then(|at: usize| entries.get(at));
        return Output::ok(match entry.map(|entry| &entry.said) {
            Some(Said::Failed(_, lines)) => lines.clone(),
            _ => String::new(),
        });
    }
    let place = |name, after| value(name).map(|at| at.parse().map(|at: usize| at + after));
    let from = match place("--cursor=", 0).or(place("--after-cursor=", 1)) {
        Some(Ok(at)) => at,
        Some(Err(_)) => return Output::failed("Failed to seek to cursor: Invalid argument", 1),
        None => 0,
    };
    let unit = value("UNIT=");
    let selected = entries.iter().enumerate().skip(from).filter(|(_, entry)| {
        let id = match entry.said {
            Said::Failed(..) => MESSAGE,
            Said::Started | Said::Skipped => STARTED,
        };
        words.contains(&format!("MESSAGE_ID={id}").as_str())
            && unit.is_none_or(|unit| unit == entry.unit)
    });
    let records = selected.map(|(at, entry)| {
        let (result, run) = match &entry.said {
            Said::Failed(result, _) => (Some(result), at.to_string()),
            Said::Started => (None, at.to_string()),
            Said::Skipped => (None, String::new()),
        };
        let record = serde_json::json!({
            "__CURSOR": at.to_string(),
            "UNIT": entry.unit,
            "UNIT_RESULT": result,
            "INVOCATION_ID": run,
        });
        format!("{record}\n")
    });
    Output::ok(records.collect::<String>())
}

/// Reverts `inner` to the system named by its profile, as the rollback service does. The timer
/// stays armed until it elapses or is stopped.
fn revert(inner: &mut Inner) {
    let profile = inner.state.profile.clone();
    switched(inner, profile.clone());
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
    switched(inner, system.clone());
    inner.activation = Activation::Inactive;
    activated(inner, system);
    Ok(())
}

/// Makes `system` the one that `inner` runs. Its `locketd` starts in place of the one that runs, if
/// it is of another release of locket.
fn switched(inner: &mut Inner, system: StorePath) {
    let before = std::mem::replace(&mut inner.state.current, system);
    if let Some(hosts) = inner.hosts.upgrade()
        && hosts.nix().brought(&before) != hosts.nix().brought(&inner.state.current)
    {
        hosts.restarted(&inner.host);
    }
}

/// Records that `inner` activated `system`, now.
fn activated(inner: &mut Inner, system: StorePath) {
    let now = inner.clock.now();
    inner.activations.push((now, system.clone()));
    inner.ops.push(Op::Activated(system));
}

/// Runs nix-darwin's activation job, which goes on where the machine's kernel is stopped. A run whose
/// output cannot be written fails.
async fn activate(machine: Weak<Mutex<Inner>>) {
    tokio::time::sleep(STARTS).await;
    if let Some(inner) = machine.upgrade() {
        inner.lock().job = Job::Running;
    }
    tokio::time::sleep(RUNS).await;
    let Some(inner) = machine.upgrade() else {
        return;
    };
    let mut inner = inner.lock();
    let status = if inner.failing {
        let _ = written(&inner.root.join(LOGS).join(OUTPUT));
        1
    } else {
        let profile = inner.state.profile.clone();
        switched(&mut inner, profile.clone());
        activated(&mut inner, profile);
        0
    };
    inner.job = Job::Ended(Some(status));
}

/// Returns the generation of the entry of `entries` that systemd-boot picks, with what it boots and its
/// mark, and uses its try: the newest that has a try left or is marked good, or the newest of all where
/// there is none.
fn picked(entries: &mut BTreeMap<u32, (StorePath, Mark)>) -> (u32, StorePath, Mark) {
    let mut newest = entries.iter().rev();
    let bootable = newest.find(|(_, (_, mark))| *mark != Mark::Tried);
    let picked = bootable.or(entries.last_key_value());
    let generation = *picked.expect("a machine has an entry").0;
    let (system, mark) = entries.get_mut(&generation).expect("it is picked");
    if *mark == Mark::Untried {
        *mark = Mark::Tried;
    }
    (generation, system.clone(), *mark)
}

/// Starts a boot of `inner`, with no transient units and no file that confirms it. The entry of the
/// boot before is marked good first if that file exists.
///
/// # Errors
///
/// Returns the error of a file that cannot be removed.
fn booted(inner: &mut Inner) -> io::Result<()> {
    if inner.nixos {
        if let Some(before) = inner.counted.take()
            && inner.root.join(CONFIRMED).exists()
            && let Some((_, mark)) = inner.entries.get_mut(&before)
        {
            *mark = Mark::Good;
        }
        let newest = inner.entries.last_key_value();
        let untried = matches!(newest, Some((_, (_, Mark::Untried))));
        let mut entry = picked(&mut inner.entries);
        if inner.failing_boots && untried {
            entry = picked(&mut inner.entries);
        }
        let (generation, system, mark) = entry;
        inner.counted = (mark != Mark::Good).then_some(generation);
        inner.state.current = system;
    } else {
        inner.state.current = inner.state.profile.clone();
    }
    inner.timer = None;
    inner.activation = Activation::Inactive;
    (inner.job, inner.run) = (Job::Ended(None), None);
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
