//! [`Converge`]: every host moves itself to the system the newest `Declaration` names for it, and
//! reports the system it runs.
//!
//! The process observes what the host's boot and its last switch left ([`observed`]) at its
//! start, on each reload of its unit, and once a switch's unit has ended without one. The
//! observation reads the disk and nothing else: the links to the system the host runs, the system
//! it booted and the system its profile names, and the trial the state directory records. Each
//! reconcile runs once the newest `Declaration` names this host, whose log then takes its
//! `Status`. It appends each failure the log is missing and removes the trial it settled, confirms
//! an unconfirmed trial of the system it runs once a new fold of the log resolves, and appends the
//! `Status` of the system the host runs once that system is committed. While a switch's unit runs
//! it waits for it. It then reads `Deploys::switch` for the system the host has committed: when
//! that names a system, it installs the system's closure, starts `belmont-nixos switch` as the
//! transient unit `belmont-switch.service`, and records the trial the unit waits for.

use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use closure::Closure;
use identity::{EndpointId, Format as _, Host, Id};
use log::{Log, Record, Writer};
use nix::{StorePath, System};
use protocol::{Declaration, Declarations, Deploys, Status, Statuses};
use tokio::process::Command;
use tokio::signal::unix::Signal;
use tokio::sync::watch;
use tracing::{info, warn};

use super::backoff::Backoff;
use super::install::{self, Installer};
use super::switch::POLL;
use super::trial::{self, Phase, Trial};
use super::{BOOTED_SYSTEM, CURRENT_SYSTEM, SWITCH_UNIT, SYSTEM_PROFILE, daemon, folded};

/// The longest `systemd-run` takes to start the switch, and `systemctl` to answer whether it
/// runs.
const START: Duration = Duration::from_secs(30);

/// Where a system states the belmont it carries, below its toplevel: every belmont that reads
/// this version of the trial states it, and a system that states none carries one before.
const VERSION: &str = "etc/belmont/version";

/// What converge reads the host from and reaches systemd with: NixOS's links and systemd's
/// programs, by default.
#[derive(Debug, Clone)]
pub(crate) struct Paths {
    /// The link to the system the host runs.
    pub(crate) current: PathBuf,
    /// The link to the system the host booted.
    pub(crate) booted: PathBuf,
    /// The system profile.
    pub(crate) profile: PathBuf,
    /// The program that starts a transient unit.
    pub(crate) systemd_run: PathBuf,
    /// The program that answers whether a unit runs.
    pub(crate) systemctl: PathBuf,
}

impl Default for Paths {
    fn default() -> Self {
        Paths {
            current: CURRENT_SYSTEM.into(),
            booted: BOOTED_SYSTEM.into(),
            profile: SYSTEM_PROFILE.into(),
            systemd_run: "systemd-run".into(),
            systemctl: "systemctl".into(),
        }
    }
}

/// The converge task: this host, the paths it reads the host from, the state directory that
/// records a switch's trial, its writer of `Status`, how it installs a closure, and the log it
/// confirms a trial against; then what it observed: the system the host runs and the system it
/// has committed, the failures to report, the trial to confirm, and the bytes of the trial this
/// observation settled.
#[derive(Debug)]
pub(crate) struct Converge {
    host: Id<Host>,
    paths: Paths,
    state: PathBuf,
    writer: Writer<Status>,
    installer: Installer,
    log: Log<Host>,
    running: System,
    committed: System,
    failures: Vec<Status>,
    confirm: Option<Trial>,
    settled: Option<Vec<u8>>,
}

/// What a host's last boot and switch left for its process to settle.
#[derive(Debug, PartialEq, Eq)]
struct Observed {
    /// The system the host has committed: the one it runs, once its profile names it or the host
    /// booted it, and the one its profile names while a switch has activated another.
    committed: System,
    /// The failed boot and the failed switch, each to append when the log is missing it.
    failures: Vec<Status>,
    /// The trial of the running system that awaits this process's confirmation.
    confirm: Option<Trial>,
    /// Whether the trial is settled, and removed once its failure is appended: its switch failed
    /// or was cut short, or its system is committed.
    settled: bool,
}

impl Converge {
    /// Returns the converge task of `host`, appending to `log`, installing with `installer`,
    /// reading the host from `paths`, and recording a switch's trial in `state`.
    ///
    /// # Errors
    ///
    /// The host's links and its trial failing to read.
    pub(crate) fn new(
        host: Id<Host>,
        log: &Log<Host>,
        installer: Installer,
        state: PathBuf,
        paths: Paths,
    ) -> Result<Self> {
        let running = system(&paths.current)?;
        let mut converge = Converge {
            host,
            paths,
            state,
            writer: log.writer(),
            installer,
            log: log.clone(),
            committed: running.clone(),
            running,
            failures: Vec::new(),
            confirm: None,
            settled: None,
        };
        converge.observe()?;
        Ok(converge)
    }

    /// Reads the host's links and the trial its state directory records, and holds what
    /// [`observed`] makes of them. A trial that fails to decode is read as such, with the reason.
    ///
    /// # Errors
    ///
    /// A link or the trial's file failing to read.
    fn observe(&mut self) -> Result<()> {
        let running = system(&self.paths.current)?;
        let booted = system(&self.paths.booted)?;
        let profile = system(&self.paths.profile)?;
        let bytes = trial::read(&self.state)?;
        let recorded = bytes.as_deref().map(|bytes| {
            Trial::decode(bytes).map_err(|error| format!("{:#}", anyhow::Error::from(error)))
        });
        let observed = observed(&running, &booted, &profile, recorded);
        self.running = running;
        self.committed = observed.committed;
        self.failures.extend(observed.failures);
        self.confirm = observed.confirm;
        self.settled = bytes.filter(|_| observed.settled);
        Ok(())
    }

    /// Reconciles on each change of the folds, and observes the host again on each of `hangups`,
    /// which a reload of the unit sends once a switch activated a system, committed it, or went
    /// back from it. A hangup ends the reconcile or the wait under way, so a trial is confirmed
    /// while an installation is still running or a failed reconcile backs off.
    ///
    /// # Errors
    ///
    /// A fold ending, and what [`Converge::observe`] returns.
    pub(crate) async fn run(
        mut self,
        mut declarations: Declarations,
        mut deploys: watch::Receiver<Deploys>,
        mut statuses: watch::Receiver<Statuses>,
        mut hangups: Signal,
    ) -> Result<Infallible> {
        let mut backoff = Backoff::default();
        loop {
            let reconciles =
                self.reconciles(&mut backoff, &mut declarations, &mut deploys, &mut statuses);
            tokio::select! {
                ended = reconciles => return ended,
                _ = hangups.recv() => {}
            }
            self.observe()?;
            info!(running = %self.running, "observed the host again");
        }
    }

    /// Reconciles, then again on each change of the folds, and after a reconcile that failed,
    /// once `backoff`'s next wait has passed.
    async fn reconciles(
        &mut self,
        backoff: &mut Backoff,
        declarations: &mut Declarations,
        deploys: &mut watch::Receiver<Deploys>,
        statuses: &mut watch::Receiver<Statuses>,
    ) -> Result<Infallible> {
        loop {
            let reconciled = self.reconcile(declarations, deploys, statuses).await;
            let changed = async {
                tokio::select! {
                    changed = declarations.changed() => changed,
                    changed = deploys.changed() => changed,
                    changed = statuses.changed() => changed,
                }
                .context("a fold ended")
            };
            backoff.next("converge", reconciled, changed).await?;
        }
    }

    /// Once the newest `Declaration` names this host: reports; waits for a switch under way and
    /// observes what it left; then installs the system `Deploys::switch` names, if any, and
    /// starts the switch to it; and so on until no switch runs and none is due.
    ///
    /// A switch's reload of this unit ends the reconcile, so the wait for a switch ends by
    /// itself only when the switch's unit ended without its reload: killed, or failing to
    /// reload. What it left is then read as at any observation. A host left on a system it has
    /// not committed is therefore switched to its target again, unless that switch failed.
    ///
    /// An installation ends once the newest `Declaration` names its system for no host
    /// (`Declaration::names`).
    async fn reconcile(
        &mut self,
        declarations: &Declarations,
        deploys: &watch::Receiver<Deploys>,
        statuses: &mut watch::Receiver<Statuses>,
    ) -> Result<()> {
        let Some(declaration) = declarations.borrow().clone() else {
            return Ok(());
        };
        let topology = declaration.payload.topology();
        if topology.name(&EndpointId::from(self.host)).is_none() {
            return Ok(());
        }
        loop {
            self.report(&declaration, deploys, statuses).await?;
            if self.switching().await? {
                while self.switching().await? {
                    tokio::time::sleep(POLL).await;
                }
                self.observe()?;
                info!(running = %self.running, "the switch ended; observed the host again");
                continue;
            }
            let Some((system, closure)) = self.target(&declaration, deploys, statuses) else {
                return Ok(());
            };
            let providers = install::providers(&declaration).collect();
            let mut daemon = daemon().await?;
            let install =
                self.installer
                    .install(system.store_path(), closure, providers, &mut daemon);
            let mut newest = declarations.clone();
            let undeclared = newest.wait_for(|newest| {
                let named = newest.as_ref().map(|newest| newest.payload.names(&system));
                named != Some(true)
            });
            tokio::select! {
                installed = install => installed?,
                _ = undeclared => {
                    info!(%system, "the newest declaration names the system for no host; leaving the installation");
                    return Ok(());
                }
            }
            self.switch(&system, &declaration, deploys, statuses)
                .await?;
        }
    }

    /// Returns the system this host switches to, and its closure: what `Deploys::switch` names
    /// for the system the host has committed.
    fn target(
        &self,
        declaration: &Record<Declaration>,
        deploys: &watch::Receiver<Deploys>,
        statuses: &watch::Receiver<Statuses>,
    ) -> Option<(System, Closure)> {
        let (deploys, statuses) = (deploys.borrow(), statuses.borrow());
        deploys.switch(declaration, &statuses, self.host, &self.committed)
    }

    /// Returns whether a switch's unit runs.
    ///
    /// # Errors
    ///
    /// `systemctl` failing to run, and outlasting [`START`].
    async fn switching(&self) -> Result<bool> {
        #[expect(
            clippy::disallowed_methods,
            reason = "the host binary alone speaks to systemd, and asks it whether the switch runs"
        )]
        let mut command = Command::new(&self.paths.systemctl);
        command
            .args(["is-active", "--quiet", SWITCH_UNIT])
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let status = tokio::time::timeout(START, command.status())
            .await
            .context("systemctl outlasted its bound")??;
        Ok(status.success())
    }

    /// Settles what the process observed, each append once the status fold holds the one before.
    ///
    /// It appends each failure the log is missing, and removes the trial the observation settled
    /// while the state directory still holds it. It confirms a trial: a new fold of the `status`
    /// topic resolves once this process has read the log's history, so the system reached the
    /// log, and while the host still runs the system the trial is recorded as confirmed, which
    /// the switch commits on; a trial of the version before is removed, which that version's
    /// switch commits on. It appends the `Status` of the system the host runs once the host has
    /// committed it.
    async fn report(
        &mut self,
        declaration: &Record<Declaration>,
        deploys: &watch::Receiver<Deploys>,
        statuses: &mut watch::Receiver<Statuses>,
    ) -> Result<()> {
        for status in self.failures.clone() {
            self.append(declaration, deploys, statuses, &status).await?;
        }
        self.failures.clear();
        if self.settled.is_some() && trial::read(&self.state)? == self.settled {
            trial::remove(&self.state)?;
        }
        self.settled = None;
        if let Some(trial) = &self.confirm {
            self.log.fold(|(): &mut (), _: Record<Status>| {}).await?;
            if system(&self.paths.current)? != self.running {
                return Ok(());
            }
            if trial.previous {
                trial::remove(&self.state)?;
            } else {
                trial::record(&self.state, &trial.with(Phase::Confirmed))?;
            }
            info!(system = %self.running, "confirmed");
            self.confirm = None;
        }
        if self.committed != self.running || system(&self.paths.current)? != self.running {
            return Ok(());
        }
        let runs = Status::new(self.running.clone(), Ok(()));
        self.append(declaration, deploys, statuses, &runs).await
    }

    /// Appends `status` when the log is missing it ([`Statuses::missing`]), and returns once the
    /// status fold holds it.
    async fn append(
        &mut self,
        declaration: &Record<Declaration>,
        deploys: &watch::Receiver<Deploys>,
        statuses: &mut watch::Receiver<Statuses>,
        status: &Status,
    ) -> Result<()> {
        let missing = statuses
            .borrow()
            .missing(self.host, status, declaration, &deploys.borrow());
        if !missing {
            return Ok(());
        }
        let offset = self.writer.append(status).await?;
        info!(system = %status.system, result = ?status.result, %offset, "reported");
        let holds = |statuses: &Statuses| {
            let newest = statuses.get(self.host);
            newest.is_some_and(|newest| newest.offset >= offset)
        };
        folded(statuses, holds).await
    }

    /// Starts the switch to `system` as its transient unit, then records the trial the unit waits
    /// for, at the version the belmont `system` carries reads. A trial that fails to record is
    /// that switch's failure: the unit activates nothing, and the failed `Status` is appended, so
    /// the switch waits for the next `Deploy`.
    async fn switch(
        &mut self,
        system: &System,
        declaration: &Record<Declaration>,
        deploys: &watch::Receiver<Deploys>,
        statuses: &mut watch::Receiver<Statuses>,
    ) -> Result<()> {
        let previous = reads_previous(&PathBuf::from(system.store_path()))?;
        start(&self.paths.systemd_run, system).await?;
        let Err(error) = trial::record(&self.state, &Trial::new(system.clone(), previous)) else {
            return Ok(());
        };
        warn!(%system, error = format!("{error:#}"), "recording the trial");
        let unrecorded = format!("recording the trial of the switch: {error:#}");
        let failure = Status::new(system.clone(), Err(unrecorded));
        self.append(declaration, deploys, statuses, &failure).await
    }
}

/// Returns what a host that runs `running`, booted `booted`, and whose profile names `profile`
/// is left with by its last boot and by the switch whose trial is `recorded`, or failed to
/// decode for the reason given. A function of these four values alone, each of which
/// [`Converge::observe`] reads from the disk.
///
/// A boot of the system the host runs, when the profile names another, is the boot loader
/// falling back from the profile's system. An unconfirmed trial of the running system awaits
/// this process's confirmation, and of any other system it is a switch that did not complete. A
/// failed trial is its failure. A confirmed trial is settled once the profile names its system;
/// while the host runs the system uncommitted its switch is committing or has ended, which
/// converge tells apart; and once the host runs another system the switch did not commit it. A
/// trial that failed to decode is a failure of the system the host runs, which names no switch.
fn observed(
    running: &System,
    booted: &System,
    profile: &System,
    recorded: Option<Result<Trial, String>>,
) -> Observed {
    let committed = running == profile || running == booted;
    let mut observed = Observed {
        committed: if committed { running } else { profile }.clone(),
        failures: Vec::new(),
        confirm: None,
        settled: false,
    };
    if booted == running && profile != booted {
        let fallback = "the boot loader fell back from it to";
        let failure = format!("{fallback} {booted}: its boots did not complete");
        observed
            .failures
            .push(Status::new(profile.clone(), Err(failure)));
    }
    match recorded {
        None => {}
        Some(Err(error)) => {
            let unread = format!("the trial failed to read: {error}");
            let failure = Status::new(running.clone(), Err(unread));
            observed.failures.push(failure);
            observed.settled = true;
        }
        Some(Ok(trial)) => {
            let runs = trial.system == *running;
            match trial.phase {
                Phase::Unconfirmed if runs => observed.confirm = Some(trial),
                Phase::Confirmed if trial.system == *profile => observed.settled = true,
                Phase::Confirmed if runs => {}
                Phase::Unconfirmed | Phase::Confirmed | Phase::Failed(_) => {
                    observed.failures.push(trial.failure());
                    observed.settled = true;
                }
            }
        }
    }
    observed
}

/// Returns whether the belmont the system at `toplevel` carries reads the trial at the version
/// before this one: it states no belmont ([`VERSION`]).
///
/// # Errors
///
/// The toplevel failing to read.
fn reads_previous(toplevel: &Path) -> Result<bool> {
    let stated = toplevel.join(VERSION);
    let states = stated.try_exists();
    Ok(!states.with_context(|| format!("reading {}", stated.display()))?)
}

/// Returns the system the link at `path` names.
fn system(path: impl AsRef<Path>) -> Result<System> {
    let path = path.as_ref();
    let target = fs_err::canonicalize(path)?;
    let store_path = target
        .to_string_lossy()
        .parse::<StorePath>()
        .with_context(|| format!("reading {} as a system", path.display()))?;
    Ok(System::from(store_path))
}

/// Starts `belmont-nixos switch <system>` as the transient unit with `systemd_run`, as
/// `nixos-rebuild` starts `switch-to-configuration`, with this unit's `PATH` and state directory.
/// systemd holds one unit of the name, so a switch under way refuses the next.
async fn start(systemd_run: &Path, system: &System) -> Result<()> {
    let program = std::env::current_exe().context("locating this program")?;
    #[expect(
        clippy::disallowed_methods,
        reason = "the host binary alone speaks to systemd, and the switch is a transient unit"
    )]
    let mut command = Command::new(systemd_run);
    command
        .arg(format!("--unit={SWITCH_UNIT}"))
        .args(["--collect", "--no-ask-password", "--quiet"])
        .arg("--service-type=exec")
        .args(["-E", "PATH", "-E", "LOCALE_ARCHIVE", "-E", "NIXOS_NO_CHECK"])
        .args(["-E", "STATE_DIRECTORY"])
        .arg(program)
        .arg("switch")
        .arg(PathBuf::from(system.store_path()))
        .stdin(Stdio::null())
        .kill_on_drop(true);
    info!(%system, "starting the switch");
    let status = tokio::time::timeout(START, command.status())
        .await
        .context("systemd-run outlasted its bound")??;
    if !status.success() {
        bail!("systemd-run starting the switch to {system} exited with {status}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use identity::{Cluster, Name, SecretKey};
    use iroh::endpoint::presets;
    use iroh::{Endpoint, RelayMode};
    use log::server::Server;
    use nix::Derivation;
    use protocol::{Build, Deploy, Roles, Topology};

    use super::*;

    /// Returns the system at a store path named `name`.
    fn named(name: &str) -> System {
        let path = format!("/nix/store/{}-{name}", "a".repeat(32));
        System::from(path.parse::<StorePath>().expect("a store path"))
    }

    // Each observation of a host's links and its trial is settled one way. A boot the boot
    // loader fell back to, and a switch that failed, was cut short, or went uncommitted before a
    // reboot, are failures to append. A trial of the running system awaits its confirmation, and
    // once confirmed, its commit. The host has committed the system it runs once the profile
    // names it or the host booted it, and until then the one its profile names. A trial of the
    // version before settles alike, and one that fails to decode is a failure of its own.
    #[test]
    fn observation_settles_each_boot_and_trial() {
        let (old, new) = (named("old"), named("new"));
        let unconfirmed = Trial::new(new.clone(), false);
        let confirmed = unconfirmed.with(Phase::Confirmed);
        let failed = unconfirmed.with(Phase::Failed("exit 1".into()));
        let observation =
            |committed: &System, failures: &[&Trial], confirm: Option<&Trial>, settled| Observed {
                committed: committed.clone(),
                failures: failures.iter().map(|trial| trial.failure()).collect(),
                confirm: confirm.cloned(),
                settled,
            };
        let recorded = |trial: &Trial| Some(Ok(trial.clone()));

        // A host that runs the system it booted and its profile names.
        assert_eq!(
            observed(&old, &old, &old, None),
            observation(&old, &[], None, false)
        );
        // The boot loader fell back from the profile's system.
        let fallen = observed(&old, &old, &new, None);
        assert_eq!((&fallen.committed, fallen.settled), (&old, false));
        assert_eq!(fallen.failures.len(), 1);
        assert_eq!(fallen.failures[0].system, new);
        // A trial under way: activated, and neither confirmed nor committed.
        assert_eq!(
            observed(&new, &old, &old, recorded(&unconfirmed)),
            observation(&old, &[], Some(&unconfirmed), false)
        );
        // A reboot during the trial, or a switch cut short before it activated the system.
        assert_eq!(
            observed(&old, &old, &old, recorded(&unconfirmed)),
            observation(&old, &[&unconfirmed], None, true)
        );
        // A failed switch, back on the system from before it, and one whose way back failed.
        assert_eq!(
            observed(&old, &old, &old, recorded(&failed)),
            observation(&old, &[&failed], None, true)
        );
        assert_eq!(
            observed(&new, &old, &old, recorded(&failed)),
            observation(&old, &[&failed], None, true)
        );
        // A confirmed trial whose switch is committing, or was killed before it committed.
        assert_eq!(
            observed(&new, &old, &old, recorded(&confirmed)),
            observation(&old, &[], None, false)
        );
        // A reboot before the commit: the system was confirmed and never committed.
        assert_eq!(
            observed(&old, &old, &old, recorded(&confirmed)),
            observation(&old, &[&confirmed], None, true)
        );
        // A committed trial: the profile names the system.
        assert_eq!(
            observed(&new, &old, &new, recorded(&confirmed)),
            observation(&new, &[], None, true)
        );
        // A trial of the version before, under way, and after a reboot.
        let previous = Trial::new(new.clone(), true);
        assert_eq!(
            observed(&new, &old, &old, recorded(&previous)),
            observation(&old, &[], Some(&previous), false)
        );
        assert_eq!(
            observed(&old, &old, &old, recorded(&previous)),
            observation(&old, &[&previous], None, true)
        );
        // A trial that fails to decode.
        let unread = observed(&old, &old, &old, Some(Err("a version".into())));
        assert_eq!((&unread.committed, unread.settled), (&old, true));
        assert_eq!(unread.failures.len(), 1);
        assert_eq!(unread.failures[0].system, old);
    }

    // A system states the belmont it carries, and one that states none carries a belmont that
    // reads the trial at the version before.
    #[test]
    fn system_that_states_no_belmont_reads_the_trial_of_the_version_before() {
        let toplevel = tempfile::tempdir().expect("a directory");
        assert!(reads_previous(toplevel.path()).expect("the toplevel"));
        let stated = toplevel.path().join(VERSION);
        fs_err::create_dir_all(stated.parent().expect("a directory")).expect("a directory");
        fs_err::write(stated, "0.57.0").expect("a file");
        assert!(!reads_previous(toplevel.path()).expect("the toplevel"));
    }

    /// A host in a temporary directory: its links, each to a store path of this machine, its
    /// state directory, the programs that stand for `systemd-run` and `systemctl`, and its log.
    struct Fixture {
        dir: tempfile::TempDir,
        server: Server,
        host: Id<Host>,
        endpoint: Endpoint,
        process: Endpoint,
    }

    /// Binds an endpoint under the key of `seed` on loopback alone, with relays disabled.
    async fn bound(seed: u8) -> Endpoint {
        Endpoint::builder(presets::Minimal)
            .secret_key(SecretKey::from_bytes(&[seed; 32]))
            .relay_mode(RelayMode::Disabled)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")
            .expect("a loopback address")
            .bind()
            .await
            .expect("an endpoint")
    }

    impl Fixture {
        /// Returns a host that runs `running`, and booted and has committed `old`, on which no
        /// switch's unit runs.
        async fn new(running: &Path, old: &Path) -> Fixture {
            let dir = tempfile::tempdir().expect("a directory");
            for name in ["state", "log"] {
                fs_err::create_dir(dir.path().join(name)).expect("a directory");
            }
            for (link, target) in [("current", running), ("booted", old), ("profile", old)] {
                symlink(target, dir.path().join(link)).expect("a link");
            }
            let started = dir.path().join("systemd-run");
            let calls = format!("echo \"$@\" >> {}.calls", started.display());
            for (program, body) in [("systemd-run", calls.as_str()), ("systemctl", "exit 3")] {
                let program = dir.path().join(program);
                fs_err::write(&program, format!("#!/bin/sh\n{body}\n")).expect("a script");
                let mode = std::fs::Permissions::from_mode(0o755);
                fs_err::set_permissions(&program, mode).expect("an executable");
            }
            let server = Server::open(dir.path().join("log"), |_: &EndpointId, _: &str| true);
            let endpoint = bound(1).await;
            Fixture {
                dir,
                server: server.expect("a log"),
                host: endpoint.id().to_string().parse().expect("an id"),
                endpoint,
                process: bound(9).await,
            }
        }

        fn state(&self) -> PathBuf {
            self.dir.path().join("state")
        }

        fn log(&self) -> Log<Host> {
            self.server.client(&self.endpoint)
        }

        /// Points the link `name` at `target`.
        fn link(&self, name: &str, target: &Path) {
            fs_err::remove_file(self.dir.path().join(name)).expect("the link");
            symlink(target, self.dir.path().join(name)).expect("a link");
        }

        /// Returns the converge task of this host, as its process makes it at its start.
        async fn converge(&self) -> Converge {
            let endpoint = Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::Disabled)
                .clear_ip_transports()
                .bind_addr("127.0.0.1:0")
                .expect("a loopback address")
                .bind()
                .await
                .expect("an endpoint");
            let path = |name| self.dir.path().join(name);
            let paths = Paths {
                current: path("current"),
                booted: path("booted"),
                profile: path("profile"),
                systemd_run: path("systemd-run"),
                systemctl: path("systemctl"),
            };
            let installer = Installer::new(endpoint, None);
            let converge = Converge::new(self.host, &self.log(), installer, self.state(), paths);
            converge.expect("the host observed")
        }

        /// Appends a `Declaration` that names this host, its own builder, and `target` as its
        /// system, then the host's `Deploy` of it, and returns the declaration's record: the
        /// log's first, as on a cluster.
        async fn declaration(&self, target: &System) -> Record<Declaration> {
            let name: Name = "host".parse().expect("a name");
            let roles =
                Roles::new(name.clone(), Vec::new(), vec![name.clone()]).expect("the roles");
            let drv_path = format!("{}.drv", target.store_path());
            let build = Build {
                derivation: Derivation::new(
                    drv_path.parse().expect("a store path"),
                    target.store_path().clone(),
                ),
                closure: Closure::from(iroh_blobs::Hash::new(b"derivation")),
                builder: Some(name.clone()),
            };
            let hosts = BTreeMap::from([(name.clone(), self.host)]);
            let payload = Declaration::new(
                Topology::new(hosts, roles).expect("a topology"),
                BTreeMap::from([(name, build)]),
            )
            .expect("a declaration");
            let author = self.process.id();
            let appended = self
                .server
                .client::<Cluster>(&self.process)
                .writer()
                .append(&payload)
                .await;
            let record = Record {
                offset: appended.expect("the declaration"),
                time: "2026-11-18T09:00:00Z".parse().expect("a time"),
                author,
                payload,
            };
            self.deploy(&record).await;
            record
        }

        /// Appends the host's successful `Deploy` for `declaration`.
        async fn deploy(&self, declaration: &Record<Declaration>) {
            let deploy = Deploy {
                host: self.host,
                declaration: declaration.offset,
                result: Ok(Closure::from(iroh_blobs::Hash::new(b"system"))),
            };
            let appended = self.log().writer().append(&deploy).await;
            appended.expect("the deploy");
        }

        /// Returns each `Status` the log holds.
        async fn statuses(&self) -> Vec<Status> {
            let folded = self.log().fold(Vec::<Record<Status>>::push).await;
            let records = folded.expect("the fold");
            let records = records.borrow();
            records
                .iter()
                .map(|record| record.payload.clone())
                .collect()
        }
    }

    /// Returns two store paths this machine's store holds, as the systems of a test.
    fn systems() -> (PathBuf, PathBuf) {
        let mut held = fs_err::read_dir("/nix/store")
            .expect("this machine's store")
            .map(|entry| entry.expect("an entry").path())
            .filter(|path| path.to_string_lossy().parse::<StorePath>().is_ok());
        let first = held.next().expect("a store path");
        (first, held.next().expect("a second store path"))
    }

    // A switch killed once its trial was confirmed, before it committed: the process appends no
    // `Status` of the system nobody committed, successful or failed, and its target is the
    // system again, so the switch is started again by itself. Once a switch of the system has
    // failed, the host waits, and the `Deploy` a repeated `apply` brings makes it the target
    // again.
    #[tokio::test]
    async fn confirmed_trial_whose_switch_ended_uncommitted_is_switched_to_again() {
        let (old, new) = systems();
        let host = Fixture::new(&new, &old).await;
        let running = system(&new).expect("a system");
        let unconfirmed = Trial::new(running.clone(), false);
        trial::record(&host.state(), &unconfirmed).expect("a trial");
        let mut converge = host.converge().await;
        let declaration = host.declaration(&running).await;
        let mut deploys = host.log().fold(Deploys::insert).await.expect("the fold");
        let mut statuses = host.log().fold(Statuses::insert).await.expect("the fold");

        let reported = converge.report(&declaration, &deploys, &mut statuses);
        reported.await.expect("the report");
        let confirmed = unconfirmed.with(Phase::Confirmed);
        assert_eq!(
            trial::recorded(&host.state()).expect("a trial"),
            Some(confirmed),
            "the confirmation is a record the switch reads"
        );
        assert!(!converge.switching().await.expect("systemctl answers"));
        converge.observe().expect("the host observed");
        let reported = converge.report(&declaration, &deploys, &mut statuses);
        reported.await.expect("the report");
        assert_eq!(host.statuses().await, []);
        let target = converge.target(&declaration, &deploys, &statuses);
        assert_eq!(target.map(|(system, _)| system), Some(running.clone()));

        let failed = Status::new(running.clone(), Err("exit 1".to_owned()));
        let appended = converge.append(&declaration, &deploys, &mut statuses, &failed);
        appended.await.expect("the failure");
        assert_eq!(converge.target(&declaration, &deploys, &statuses), None);
        host.deploy(&declaration).await;
        deploys.changed().await.expect("the fold");
        let target = converge.target(&declaration, &deploys, &statuses);
        assert_eq!(target.map(|(system, _)| system), Some(running));
    }

    // A committed trial, as the switch's reload after its commit finds it, and as the process
    // finds it once the unit of a switch whose last reload failed has ended: the process removes
    // the trial and appends the successful `Status` of the system.
    #[tokio::test]
    async fn committed_trial_is_removed_and_its_system_reported() {
        let (old, new) = systems();
        let host = Fixture::new(&new, &old).await;
        let running = system(&new).expect("a system");
        let confirmed = Trial::new(running.clone(), false).with(Phase::Confirmed);
        trial::record(&host.state(), &confirmed).expect("a trial");
        host.link("profile", &new);
        let mut converge = host.converge().await;
        let declaration = host.declaration(&running).await;
        let deploys = host.log().fold(Deploys::insert).await.expect("the fold");
        let mut statuses = host.log().fold(Statuses::insert).await.expect("the fold");

        let reported = converge.report(&declaration, &deploys, &mut statuses);
        reported.await.expect("the report");
        assert_eq!(trial::read(&host.state()).expect("no trial"), None);
        assert_eq!(host.statuses().await, [Status::new(running, Ok(()))]);
        assert_eq!(converge.target(&declaration, &deploys, &statuses), None);
    }

    // A switch from the belmont before to this one: that belmont's unit recorded the trial at
    // its version and commits once the trial is removed, and reloads nothing after. This process
    // confirms by removing the trial, records no confirmation, and reports the system once the
    // unit has committed it and ended.
    #[tokio::test]
    async fn trial_of_the_version_before_is_confirmed_by_its_removal() {
        let (old, new) = systems();
        let host = Fixture::new(&new, &old).await;
        let running = system(&new).expect("a system");
        trial::record(&host.state(), &Trial::new(running.clone(), true)).expect("a trial");
        let recorded = trial::read(&host.state())
            .expect("a trial")
            .expect("a trial");
        let status = Status::decode(&recorded).expect("a status, as the belmont before reads it");
        assert_eq!(status.system, running);
        let mut converge = host.converge().await;
        let declaration = host.declaration(&running).await;
        let deploys = host.log().fold(Deploys::insert).await.expect("the fold");
        let mut statuses = host.log().fold(Statuses::insert).await.expect("the fold");

        let reported = converge.report(&declaration, &deploys, &mut statuses);
        reported.await.expect("the report");
        assert_eq!(trial::read(&host.state()).expect("no trial"), None);
        assert_eq!(host.statuses().await, [], "the unit is yet to commit");

        host.link("profile", &new);
        converge.observe().expect("the host observed");
        let reported = converge.report(&declaration, &deploys, &mut statuses);
        reported.await.expect("the report");
        assert_eq!(host.statuses().await, [Status::new(running, Ok(()))]);
    }

    // A trial that fails to decode is a failed `Status` of the system the host runs and is
    // removed: the process starts, and its next switch records a trial of its own.
    #[tokio::test]
    async fn trial_that_fails_to_decode_is_a_failed_status() {
        let (old, _) = systems();
        let host = Fixture::new(&old, &old).await;
        let running = system(&old).expect("a system");
        fs_err::write(host.state().join("trial"), [0xff; 8]).expect("a file");
        let mut converge = host.converge().await;
        let declaration = host.declaration(&running).await;
        let deploys = host.log().fold(Deploys::insert).await.expect("the fold");
        let mut statuses = host.log().fold(Statuses::insert).await.expect("the fold");

        let reported = converge.report(&declaration, &deploys, &mut statuses);
        reported.await.expect("the report");
        assert_eq!(trial::read(&host.state()).expect("no trial"), None);
        let appended = host.statuses().await;
        assert_eq!(appended.len(), 2, "{appended:?}");
        assert_eq!(appended[0].system, running);
        let failure = appended[0].result.as_ref().expect_err("a failure");
        assert!(failure.contains("the trial failed to read"), "{failure}");
        assert_eq!(appended[1], Status::new(running, Ok(())));
    }

    // A trial that fails to record, as on a full disk: the unit converge started waits for a
    // record that never comes and activates nothing, and the process appends the switch's failed
    // `Status`, which holds the switch until the next `Deploy`.
    #[tokio::test]
    async fn trial_that_fails_to_record_is_a_failed_status() {
        let (old, new) = systems();
        let host = Fixture::new(&old, &old).await;
        let target = system(&new).expect("a system");
        let mut converge = host.converge().await;
        let declaration = host.declaration(&target).await;
        let deploys = host.log().fold(Deploys::insert).await.expect("the fold");
        let mut statuses = host.log().fold(Statuses::insert).await.expect("the fold");
        let mode = std::fs::Permissions::from_mode(0o555);
        fs_err::set_permissions(host.state(), mode).expect("a directory nothing is written in");
        let due = converge.target(&declaration, &deploys, &statuses);
        assert_eq!(due.map(|(system, _)| system), Some(target.clone()));

        let switched = converge.switch(&target, &declaration, &deploys, &mut statuses);
        switched.await.expect("the switch's failure is appended");
        let calls = fs_err::read_to_string(host.dir.path().join("systemd-run.calls"));
        assert_eq!(calls.expect("the unit was started").lines().count(), 1);
        let appended = host.statuses().await;
        assert_eq!(appended.len(), 1, "{appended:?}");
        assert_eq!(appended[0].system, target);
        let failure = appended[0].result.as_ref().expect_err("a failed switch");
        assert!(failure.contains("recording the trial"), "{failure}");
        assert_eq!(converge.target(&declaration, &deploys, &statuses), None);
    }
}
