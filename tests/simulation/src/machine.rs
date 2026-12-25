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
//! An invocation with operands other than the ones a switch passes exits unsuccessfully, as the real
//! program rejects arguments it does not recognize, and `systemd-run` refuses a transient unit
//! whose name is loaded, as systemd does: the rollback's timer while it is armed, and the
//! activation while it runs, or after it failed until its failure is reset, and the install of a boot entry
//! while that runs. While somebody else activates a
//! system, a unit that does not wait for that fails.
//!
//! The job of its backup writes what `locket-backup-save` does, to the journal on NixOS and to its file on
//! a Mac.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::Mutex;
use schema::Name;
use schema::backup::{self, Backup};
use schema::nix::StorePath;
use schema::service::{MESSAGE, STARTED};
use tokio_util::task::AbortOnDropHandle;

use crate::clock::Paused;
use crate::error::Result;
use crate::hosts::Hosts;
use crate::programs::Output;

const CURRENT: &str = "/run/current-system";

const PROFILE: &str = "/nix/var/nix/profiles/system";

/// The name of the timer and service that revert an unconfirmed switch.
const ROLLBACK: &str = "locket-rollback";

/// The name of the transient unit an activation runs in.
const SWITCH: &str = "locket-switch";

const TIMER: &str = "locket-rollback.timer";

const REVERT: &str = "locket-rollback.service";

const ACTIVATION: &str = "locket-switch.service";

/// How long the host's check of a counted boot waits: `confirm-timeout`'s default.
const CHECK: Duration = Duration::from_secs(600);

/// The generations that the boot menu has an entry of: `nixosModules.host`'s `configurationLimit`.
const ENTRIES: usize = 4;

/// The file whose existence confirms the current boot, relative to the host's root.
const CONFIRMED: &str = "run/locket/confirmed";

/// The directory of files that a boot does not keep, relative to the host's root: a memory
/// filesystem on NixOS, and a directory a Mac clears at boot.
const RUN: &str = "run";

/// The paths below a NixOS host's root that a boot keeps, as `nixosModules.host` configures them:
/// the ESP, the disk's `persist` partition, what binds from it (`/nix`, `/etc/machine-id`), and
/// each path of `environment.persistence."/persist"`.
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

const BOOT: &str = "locket-boot";

const CHECKING: &str = "locket-boot-check.service";

const UNITS: [&str; 3] = [TIMER, REVERT, ACTIVATION];

const SHOWN: &str = "--property=Id,ActiveState,Result";

const LOGS: &str = "var/log/locket";

/// The options that `systemd-run` accepts in addition to `--unit=`, `--on-active=` and the limit of
/// an activation, which every simulated one ends within.
const OPTIONS: [&str; 8] = [
    "--timer-property=RemainAfterElapse=no",
    "--service-type=exec",
    "--quiet",
    "--setenv=NIXOS_NO_CHECK=1",
    "--wait",
    "--pipe",
    "--collect",
    "--property=TimeoutStartSec=infinity",
];

/// The file that `switch-to-configuration` locks while it runs.
const LOCK: &str = "/run/nixos/switch-to-configuration.lock";

/// What `switch-to-configuration` writes, and exits with, where another has the lock.
const LOCKED: (&str, u8) = ("Could not acquire lock", 11);

/// What it writes where it cannot install the boot entry.
const FULL: &str = "OSError: [Errno 28] No space left on device";

const JOB: &str = "system/org.nixos.locket-activate";

const BACKUP: &str = "system/org.nixos.locket-backup";

/// The weekly check of the backup, which runs in no simulation.
const CHECK_OF_BACKUP: &str = "system/org.nixos.locket-backup-check";

/// The last line that a failing backup writes.
const UNSAVED: &str = "error: the storage does not answer";

/// How long launchd takes to start nix-darwin's activation job.
const STARTS: Duration = Duration::from_secs(1);

/// How long the unit runs that installs a boot entry.
const INSTALLS: Duration = Duration::from_secs(2);

/// How long an activation runs.
const RUNS: Duration = Duration::from_secs(20);

const OUTPUT: &str = "activate.log";

/// The last line a failing activation writes.
pub const FAILURE: &str = "error: the unit `sshd.service` failed to start";

/// The systems a machine runs and boots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub current: StorePath,
    pub profile: StorePath,
    pub activating: Option<StorePath>,
    pub confirmed: bool,
    pub boots: u32,
    pub boot_id: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Activation {
    #[default]
    Inactive,
    Running,
    Failed,
}

#[derive(Debug)]
struct Entry {
    unit: String,
    said: Said,
}

#[derive(Debug)]
enum Said {
    Failed(String, String),
    Started,
    /// Its start was skipped, as a condition of it is not met.
    Skipped,
    Wrote(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Job {
    Ended(Option<u8>),
    /// Its process is there, and is not the job's program yet, for [`STARTS`].
    Starting,
    Running,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    /// It has one try left.
    Untried,
    /// Its one try is used, and its boot was not confirmed.
    Tried,
    /// A boot of it was confirmed.
    Good,
}

#[derive(Debug)]
struct Inner {
    host: Name,
    hosts: Weak<Hosts>,
    state: State,
    activation: Activation,
    activating: StorePath,
    root: PathBuf,
    /// Whether an activation fails and writes [`FAILURE`].
    failing: bool,
    /// Whether somebody else activates a system.
    locked: bool,
    /// Whether the unit runs that installs a boot entry.
    installing: bool,
    /// Whether the ESP has no room for another boot entry.
    full: bool,
    /// Whether a backup fails and writes [`UNSAVED`].
    unsaved: bool,
    /// How often a Mac has run the job of its backup since it booted, and how that last exited.
    backups: (u32, u8),
    timer: Option<AbortOnDropHandle<()>>,
    entries: BTreeMap<u32, (StorePath, Mark)>,
    /// The generation of the current boot's entry if that is counted, that is, was not marked good
    /// when it booted.
    counted: Option<u32>,
    /// The check of the current boot, until it is confirmed.
    check: Option<AbortOnDropHandle<()>>,
    job: Job,
    run: Option<AbortOnDropHandle<()>>,
    rebooting: bool,
    /// Whether the machine runs NixOS, whose root is a memory filesystem.
    nixos: bool,
    clock: Paused,
    journal: Vec<Entry>,
    activations: Vec<(Duration, StorePath)>,
}

/// A host's machine.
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

fn boot_id(boots: u32) -> String {
    format!("{boots:08x}-0000-4000-8000-000000000000")
}

impl Machine {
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
            root,
            failing: false,
            locked: false,
            installing: false,
            full: false,
            unsaved: false,
            backups: (0, 0),
            timer: None,
            counted: None,
            check: None,
            job: Job::Ended(None),
            run: None,
            rebooting: false,
            nixos,
            clock,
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

    /// Returns whether the machine boots the system that runs until another is installed, whenever
    /// its power goes: a boot of it was confirmed.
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

    pub(crate) fn activations(&self) -> Vec<(Duration, StorePath)> {
        self.inner.lock().activations.clone()
    }

    /// Makes each activation from now on fail and write [`FAILURE`].
    pub fn fail(&self) {
        self.inner.lock().failing = true;
    }

    /// Makes each activation from now on succeed, as before [`Machine::fail`].
    pub fn succeed(&self) {
        self.inner.lock().failing = false;
    }

    /// Begins somebody else's activation, or ends it.
    pub fn lock(&self, locked: bool) {
        self.inner.lock().locked = locked;
    }

    /// Fills the ESP, or empties it.
    pub fn fill(&self, full: bool) {
        self.inner.lock().full = full;
    }

    /// Lets the time pass that `systemd-run` takes with `words`: until nobody else activates a system, for a
    /// unit that waits for that, and until a boot entry is installed. Fails if the machine restarts meanwhile.
    pub(crate) async fn unit(&self, words: &[&str]) -> io::Result<()> {
        let boots = self.state().boots;
        let timer = words.iter().any(|word| word.starts_with("--on-active="));
        if !timer && words.iter().any(|word| waits(word)) {
            unlocked(&Arc::downgrade(&self.inner)).await;
        }
        let installs = words.contains(&format!("--unit={BOOT}").as_str());
        if installs && !std::mem::replace(&mut self.inner.lock().installing, true) {
            tokio::time::sleep(INSTALLS).await;
            self.inner.lock().installing = false;
        }
        match self.state().boots == boots {
            true => Ok(()),
            false => Err(io::Error::other("the machine restarted")),
        }
    }

    /// Makes each backup from now on fail, or, if not `failing`, succeed.
    pub fn break_backup(&self, failing: bool) {
        self.inner.lock().unsaved = failing;
    }

    /// Runs the job of the host's backup.
    pub(crate) fn back_up(&self) -> Result<()> {
        let mut inner = self.inner.lock();
        let time = inner.clock.now().as_millis();
        let written = match inner.unsaved {
            true => UNSAVED.to_owned(),
            false => serde_json::json!(Backup {
                host: self.host.clone(),
                time: u64::try_from(time).expect("the time fits in 64 bits"),
                files: 1234,
                bytes: 5 << 30,
                added: 12 << 20,
                size: 40 << 30,
            })
            .to_string(),
        };
        if !inner.nixos {
            inner.backups = (inner.backups.0 + 1, u8::from(inner.unsaved));
            let log = inner.root.join(LOGS).join(format!("{}.log", backup::JOB));
            return Ok(write(&log, &written)?);
        }
        let said = match inner.unsaved {
            true => vec![Said::Failed("exit-code".to_owned(), written)],
            false => vec![Said::Wrote(written), Said::Started],
        };
        let unit = format!("{}.service", backup::JOB);
        let said = said.into_iter().map(|said| Entry {
            unit: unit.clone(),
            said,
        });
        inner.journal.extend(said);
        Ok(())
    }

    /// Stops the host's kernel, boots the machine (`Machine::restart`), and starts the kernel
    /// again.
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

    /// Empties the files a boot does not keep.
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

    pub(crate) fn rebooting(&self) -> io::Result<bool> {
        let rebooting = std::mem::take(&mut self.inner.lock().rebooting);
        if rebooting {
            self.restart()?;
        }
        Ok(rebooting)
    }

    /// Boots the machine: a Mac into the system that its profile names, and NixOS from the entry
    /// that systemd-boot picks, whose check starts if the boot is counted.
    fn restart(&self) -> io::Result<()> {
        let mut inner = self.inner.lock();
        booted(&mut inner)?;
        inner.check = inner.counted.is_some().then(|| {
            let machine = self.clone();
            AbortOnDropHandle::new(tokio::spawn(async move { machine.check().await }))
        });
        Ok(())
    }

    /// Reboots the machine, as `locket-boot-check.service` does, unless its boot is confirmed
    /// within [`CHECK`].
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

    pub(crate) fn run(&self, program: &str, words: &[&str], root: &Path) -> io::Result<Output> {
        let mut inner = self.inner.lock();
        Ok(match (program, words) {
            ("readlink", ["-f", CURRENT, PROFILE]) => Output::ok(format!(
                "{}\n{}\n",
                inner.state.current, inner.state.profile
            )),
            ("readlink", ["-f", file]) => {
                let file = file.replace(CURRENT, inner.state.current.as_str());
                let root = fs_err::canonicalize(root)?;
                let leads = fs_err::canonicalize(root.join(file.trim_start_matches('/')))?;
                let leads = leads.strip_prefix(&root).unwrap_or(&leads);
                Output::ok(format!("/{}\n", leads.display()))
            }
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
                inner.state.profile = system;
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
                Some(_) => Output::ok(String::new()),
                None => Output::failed(&format!("Unit {TIMER} not loaded."), 5),
            },
            ("systemctl", ["reboot"]) => {
                inner.rebooting = true;
                Output::ok(String::new())
            }
            ("systemctl", ["show", "--property=Job", "--value", CHECKING]) => {
                let runs = inner.counted.is_some() && !root.join(CONFIRMED).exists();
                Output::ok(if runs { "1\n" } else { "\n" })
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
            ("launchctl", ["print", job @ (BACKUP | CHECK_OF_BACKUP)]) => {
                let (runs, exited) = match *job {
                    BACKUP => inner.backups,
                    _ => (0, 0),
                };
                let exited = match runs {
                    0 => "(never exited)".to_owned(),
                    _ => exited.to_string(),
                };
                Output::ok(format!(
                    "{job} = {{\n\tstate = not running\n\n\truns = {runs}\n\tlast exit code = {exited}\n}}\n"
                ))
            }
            (program, words) => {
                let error = format!("error: not modelled: {program} {}", words.join(" "));
                Output::failed(&error, 127)
            }
        })
    }

    fn transient(&self, inner: &mut Inner, words: &[&str]) -> io::Result<Output> {
        let refused = || {
            let error = format!("error: not modelled: systemd-run {}", words.join(" "));
            Ok(Output::failed(&error, 1))
        };
        let known = |option: &&str| {
            OPTIONS.contains(option)
                || waits(option)
                || option.starts_with("--unit=")
                || option.starts_with("--on-active=")
                || option.starts_with("--property=RuntimeMaxSec=")
                || output(option).iter().any(Option::is_some)
        };
        if let [options @ .., "true"] = words
            && options.iter().all(known)
        {
            return Ok(Output::ok(String::new()));
        }
        let [options @ .., switch, action] = words else {
            return refused();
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
            BOOT => inner.installing,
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
                    unlocked(&elapsing).await;
                    if let Some(inner) = elapsing.upgrade() {
                        let mut inner = inner.lock();
                        inner.timer = None;
                        revert(&mut inner);
                    }
                });
                inner.timer = Some(AbortOnDropHandle::new(timer));
            }
            (BOOT, None) if inner.locked => return Ok(Output::failed(LOCKED.0, LOCKED.1)),
            (BOOT, None) if inner.full => return Ok(Output::failed(FULL, 1)),
            (SWITCH, None) if inner.locked => {
                inner.activation = Activation::Failed;
                log.as_deref().map(|log| write(log, LOCKED.0)).transpose()?;
            }
            (BOOT, None) => {
                // The entry of a generation keeps its mark.
                let newest = inner.entries.last_key_value();
                let (newest, (boots, _)) = newest.expect("a machine has an entry");
                if *boots != system {
                    let generation = newest + 1;
                    let entry = (system, Mark::Untried);
                    inner.entries.insert(generation, entry);
                }
                while inner.entries.len() > ENTRIES {
                    inner.entries.pop_first();
                }
            }
            (SWITCH, None) => {
                inner.activation = Activation::Running;
                inner.activating = system;
                let run = switching(Arc::downgrade(&self.inner), log);
                inner.run = Some(AbortOnDropHandle::new(tokio::spawn(run)));
            }
            _ => return refused(),
        }
        Ok(Output::ok(String::new()))
    }
}

fn journal(entries: &[Entry], words: &[&str]) -> Output {
    let value = |name: &str| words.iter().find_map(|word| word.strip_prefix(name));
    if let Some(run) = value("_SYSTEMD_INVOCATION_ID=") {
        let entry = run.parse().ok().and_then(|at: usize| entries.get(at));
        return Output::ok(match entry.map(|entry| &entry.said) {
            Some(Said::Failed(_, lines)) => lines.clone(),
            _ => String::new(),
        });
    }
    if let Some(unit) = value("_SYSTEMD_UNIT=") {
        let written = entries.iter().rev().filter(|entry| entry.unit == unit);
        let mut written = written.filter_map(|entry| match &entry.said {
            Said::Failed(_, lines) | Said::Wrote(lines) => Some(lines),
            Said::Started | Said::Skipped => None,
        });
        return Output::ok(
            written
                .next()
                .map_or(String::new(), |line| format!("{line}\n")),
        );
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
            Said::Wrote(_) => return false,
        };
        words.contains(&format!("MESSAGE_ID={id}").as_str())
            && unit.is_none_or(|unit| unit == entry.unit)
    });
    let records = selected.map(|(at, entry)| {
        let (result, run) = match &entry.said {
            Said::Failed(result, _) => (Some(result), at.to_string()),
            Said::Started => (None, at.to_string()),
            Said::Skipped | Said::Wrote(_) => (None, String::new()),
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

/// Reverts `inner` to the system named by its profile, as the rollback service does.
fn revert(inner: &mut Inner) {
    let profile = inner.state.profile.clone();
    switched(inner, profile);
}

/// Ends the activation of a NixOS machine once it has run for [`RUNS`].
async fn switching(machine: Weak<Mutex<Inner>>, log: Option<PathBuf>) {
    tokio::time::sleep(RUNS).await;
    let Some(inner) = machine.upgrade() else {
        return;
    };
    let mut inner = inner.lock();
    if inner.failing {
        inner.activation = Activation::Failed;
        let _ = log.as_deref().map(|log| write(log, FAILURE));
    } else {
        let system = inner.activating.clone();
        inner.activation = Activation::Inactive;
        switched(&mut inner, system.clone());
        activated(&mut inner, system);
    }
}

fn switched(inner: &mut Inner, system: StorePath) {
    let before = std::mem::replace(&mut inner.state.current, system);
    if let Some(hosts) = inner.hosts.upgrade() {
        let another = hosts.format_of(&before) != hosts.format_of(&inner.state.current);
        hosts.switched(&inner.host, another);
    }
}

fn activated(inner: &mut Inner, system: StorePath) {
    let now = inner.clock.now();
    inner.activations.push((now, system));
}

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
        let _ = write(&inner.root.join(LOGS).join(OUTPUT), FAILURE);
        1
    } else {
        let profile = inner.state.profile.clone();
        switched(&mut inner, profile.clone());
        activated(&mut inner, profile);
        0
    };
    inner.job = Job::Ended(Some(status));
}

/// Returns the generation of the entry of `entries` that systemd-boot picks, with what it boots and
/// its mark, and uses its try: the newest that has a try left or is marked good, or the newest of
/// all where there is none.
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

/// Starts a boot of `inner`, with no transient units and no file that confirms it.
fn booted(inner: &mut Inner) -> io::Result<()> {
    if inner.nixos {
        if let Some(before) = inner.counted.take()
            && inner.root.join(CONFIRMED).exists()
            && let Some((_, mark)) = inner.entries.get_mut(&before)
        {
            *mark = Mark::Good;
        }
        let (generation, system, mark) = picked(&mut inner.entries);
        inner.counted = (mark != Mark::Good).then_some(generation);
        inner.state.current = system;
    } else {
        inner.state.current = inner.state.profile.clone();
    }
    inner.timer = None;
    inner.installing = false;
    inner.activation = Activation::Inactive;
    (inner.job, inner.run) = (Job::Ended(None), None);
    inner.backups = (0, 0);
    removed(&inner.root.join(CONFIRMED))?;
    inner.state.boots += 1;
    inner.state.boot_id = boot_id(inner.state.boots);
    Ok(())
}

/// Removes each path below `root.join(below)` that [`PERSISTED`] does not name, keeping each
/// directory that contains a path it names.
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

fn removed(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs_err::remove_dir_all(path),
        Ok(_) => fs_err::remove_file(path),
        Err(_) => Ok(()),
    }
}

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

/// Returns whether `option` has a unit wait until no `switch-to-configuration` has the [`LOCK`].
fn waits(option: &str) -> bool {
    let command = option.strip_prefix("--property=ExecStartPre=-");
    let words: Vec<&str> = command.unwrap_or_default().split(' ').collect();
    matches!(words.as_slice(), [flock, LOCK, ends]
        if flock.ends_with("/sw/bin/flock") && ends.ends_with("/sw/bin/true"))
}

/// Waits until nobody else activates a system on `machine`.
async fn unlocked(machine: &Weak<Mutex<Inner>>) {
    while machine.upgrade().is_some_and(|inner| inner.lock().locked) {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

fn output(option: &str) -> [Option<&str>; 2] {
    ["StandardOutput", "StandardError"].map(|stream| {
        option
            .strip_prefix("--property=")
            .and_then(|property| property.strip_prefix(stream))
            .and_then(|property| property.strip_prefix("=truncate:/"))
    })
}

fn write(log: &Path, line: &str) -> io::Result<()> {
    if let Some(directory) = log.parent() {
        fs_err::create_dir_all(directory)?;
    }
    fs_err::write(log, format!("{line}\n"))
}
