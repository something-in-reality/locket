//! [`Converge`]: every host moves itself to the system the newest `Declaration` names for it, and
//! reports the system it runs.
//!
//! The process observes at its start, and on each reload of its unit, what the host's boot and its
//! last switch left ([`observed`]). The observation reads the disk and nothing else: the links to
//! the system the host runs, the system it booted and the system its profile names, and the trial
//! the state directory records. Each reconcile runs once the newest `Declaration` names this host,
//! whose log then takes its `Status`. It appends each failure the log is missing. It confirms an
//! unconfirmed trial of the system it runs, by recording the confirmation once a new fold of the
//! log resolves, and waits a bound for the switch to commit the system, which the switch's reload
//! ends; past the bound it appends the failure. It removes a trial that is settled, and appends
//! the `Status` of the system the host runs once that system is committed. It then reads
//! `Deploys::switch`: when that names a system, it installs the system's closure, starts
//! `belmont-nixos switch` as the transient unit `belmont-switch.service`, and records the trial
//! the unit waits for.

use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use identity::{EndpointId, Host, Id};
use log::{Log, Offset, Record, Writer};
use nix::{StorePath, System};
use protocol::{Declaration, Declarations, Deploys, Status, Statuses};
use tokio::process::Command;
use tokio::signal::unix::Signal;
use tokio::sync::watch;
use tracing::{info, warn};

use super::backoff::Backoff;
use super::install::{self, Installer};
use super::switch::{self, Phase};
use super::{BOOTED_SYSTEM, CURRENT_SYSTEM, SWITCH_UNIT, SYSTEM_PROFILE, daemon, folded};

/// The longest `systemd-run` takes to start the switch.
const START: Duration = Duration::from_secs(30);

/// The failure of a trial this process confirmed and the switch did not commit.
const UNCOMMITTED: &str = "the system was confirmed, and the switch did not commit it";

/// What converge reads the host from and starts the switch with: NixOS's links and systemd's
/// program, by default.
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
}

impl Default for Paths {
    fn default() -> Self {
        Paths {
            current: CURRENT_SYSTEM.into(),
            booted: BOOTED_SYSTEM.into(),
            profile: SYSTEM_PROFILE.into(),
            systemd_run: "systemd-run".into(),
        }
    }
}

/// The converge task: this host, the paths it reads the host from, the state directory that
/// records a switch's trial, its writer of `Status`, how it installs a closure, the log it
/// confirms a trial against, and the longest a confirmed trial takes to commit; then what it
/// observed: the system the host runs and whether that system is committed, the failures to
/// report, the trial of the running system that is yet to settle, and the trial as recorded.
#[derive(Debug)]
pub(crate) struct Converge {
    host: Id<Host>,
    paths: Paths,
    state: PathBuf,
    writer: Writer<Status>,
    installer: Installer,
    log: Log,
    commit: Duration,
    running: System,
    committed: bool,
    failures: Vec<Status>,
    trial: Option<Trial>,
    recorded: Option<Status>,
}

/// A trial of the system the host runs that is yet to settle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trial {
    /// The switch waits for this process to confirm the system.
    Unconfirmed,
    /// This process confirmed the system, and the switch is yet to commit it.
    Uncommitted,
}

/// What a host's last boot and switch left for its process to settle.
#[derive(Debug, Default, PartialEq, Eq)]
struct Observed {
    /// Whether the system the host runs is committed: its profile names it, or the host booted
    /// it. A system a switch activated is neither until the switch commits it.
    committed: bool,
    /// The failed boot and the failed switch, each to append when the log is missing it.
    failures: Vec<Status>,
    /// The trial of the running system that is yet to settle.
    trial: Option<Trial>,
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
        log: &Log,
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
            commit: switch::COMMIT,
            running,
            committed: false,
            failures: Vec::new(),
            trial: None,
            recorded: None,
        };
        converge.observe()?;
        Ok(converge)
    }

    /// Reads the host's links and the trial its state directory records, and holds what
    /// [`observed`] makes of them.
    ///
    /// # Errors
    ///
    /// A link or the trial failing to read.
    fn observe(&mut self) -> Result<()> {
        let running = system(&self.paths.current)?;
        let booted = system(&self.paths.booted)?;
        let profile = system(&self.paths.profile)?;
        self.recorded = switch::trial(&self.state)?;
        let observed = observed(&running, &booted, &profile, self.recorded.as_ref());
        self.running = running;
        self.committed = observed.committed;
        self.failures.extend(observed.failures);
        self.trial = observed.trial;
        Ok(())
    }

    /// Reconciles on each change of the folds, and observes the host again on each of `hangups`,
    /// which a reload of the unit sends once a switch activated a system, committed it, or went
    /// back from it. A hangup ends the reconcile or the wait under way, so a trial is confirmed
    /// while an installation is still running or a failed reconcile backs off.
    ///
    /// The host is observed at its process's start and on a hangup, and at no other time: a
    /// switch signals once what it changed is to be read.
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

    /// Once the newest `Declaration` names this host, reports, then installs the system
    /// `Deploys::switch` names, if any, and starts the switch to it. The installation ends once
    /// the newest `Declaration` names another system for this host.
    async fn reconcile(
        &mut self,
        declarations: &Declarations,
        deploys: &watch::Receiver<Deploys>,
        statuses: &mut watch::Receiver<Statuses>,
    ) -> Result<()> {
        let Some(declaration) = declarations.borrow().clone() else {
            return Ok(());
        };
        let topology = &declaration.payload.topology;
        if topology.name(&EndpointId::from(self.host)).is_none() {
            return Ok(());
        }
        self.report(&declaration, deploys, statuses).await?;
        let target =
            deploys
                .borrow()
                .switch(&declaration, &statuses.borrow(), self.host, &self.running);
        let Some((system, closure)) = target else {
            return Ok(());
        };
        let providers = install::providers(&declaration).collect();
        let mut daemon = daemon().await?;
        let install = self
            .installer
            .install(system.store_path(), closure, providers, &mut daemon);
        let mut newest = declarations.clone();
        let undeclared = newest.wait_for(|newest| {
            let build = newest
                .as_ref()
                .and_then(|newest| newest.payload.build(self.host));
            build.is_none_or(|build| build.system() != system)
        });
        tokio::select! {
            installed = install => installed?,
            _ = undeclared => {
                info!(%system, "the newest declaration names another system; leaving the installation");
                return Ok(());
            }
        }
        self.switch(&system, &declaration, deploys, statuses).await
    }

    /// Settles what the process observed, each append once the status fold holds the one before.
    ///
    /// It appends each failure the log is missing. It confirms an unconfirmed trial: a new fold of
    /// the `status` topic resolves once this process has read the log's history, so the system
    /// reached the log, and while the host still runs the system the trial is recorded as
    /// confirmed, which the switch commits on. It then waits its bound for the switch to commit,
    /// whose reload of the unit ends this reconcile; past the bound, the confirmed system's
    /// failure is appended, and its trial stays for the next observation. It removes the trial
    /// the process observed once that is settled, and appends the `Status` of the system the
    /// host runs once that is committed.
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
        if self.trial == Some(Trial::Unconfirmed) {
            self.log.fold(|(): &mut (), _: Record<Status>| {}).await?;
            if system(&self.paths.current)? != self.running {
                return Ok(());
            }
            switch::record(&self.state, &switch::confirmed(&self.running))?;
            info!(system = %self.running, "confirmed");
            self.trial = Some(Trial::Uncommitted);
        }
        if self.trial == Some(Trial::Uncommitted) {
            let uncommitted = Status::new(self.running.clone(), Err(UNCOMMITTED.to_owned()));
            if self.missing(declaration, deploys, statuses, &uncommitted) {
                tokio::time::sleep(self.commit).await;
                warn!(system = %self.running, bound = ?self.commit, "the switch did not commit");
                self.append(declaration, deploys, statuses, &uncommitted)
                    .await?;
            }
            return Ok(());
        }
        if let Some(recorded) = &self.recorded
            && switch::trial(&self.state)?.as_ref() == Some(recorded)
        {
            switch::remove(&self.state)?;
        }
        self.recorded = None;
        if !self.committed || system(&self.paths.current)? != self.running {
            return Ok(());
        }
        let runs = Status::new(self.running.clone(), Ok(()));
        self.append(declaration, deploys, statuses, &runs).await
    }

    /// Returns whether the log is missing `status` from this host.
    fn missing(
        &self,
        declaration: &Record<Declaration>,
        deploys: &watch::Receiver<Deploys>,
        statuses: &watch::Receiver<Statuses>,
        status: &Status,
    ) -> bool {
        let since = deploys
            .borrow()
            .get(declaration, self.host)
            .filter(|_| {
                declaration
                    .payload
                    .build(self.host)
                    .is_some_and(|build| build.system() == status.system)
            })
            .map_or(Offset::default(), |deploy| deploy.offset);
        statuses.borrow().missing(self.host, status, since)
    }

    /// Appends `status` when the log is missing it, and returns once the status fold holds it.
    async fn append(
        &mut self,
        declaration: &Record<Declaration>,
        deploys: &watch::Receiver<Deploys>,
        statuses: &mut watch::Receiver<Statuses>,
        status: &Status,
    ) -> Result<()> {
        if !self.missing(declaration, deploys, statuses, status) {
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
    /// for. A trial that fails to record is that switch's failure: the unit activates nothing,
    /// and the failed `Status` is appended, so the switch waits for the next `Deploy`.
    async fn switch(
        &mut self,
        system: &System,
        declaration: &Record<Declaration>,
        deploys: &watch::Receiver<Deploys>,
        statuses: &mut watch::Receiver<Statuses>,
    ) -> Result<()> {
        start(&self.paths.systemd_run, system).await?;
        let Err(error) = switch::record(&self.state, &switch::unconfirmed(system)) else {
            return Ok(());
        };
        warn!(%system, error = format!("{error:#}"), "recording the trial");
        let unrecorded = format!("recording the trial of the switch: {error:#}");
        let failure = Status::new(system.clone(), Err(unrecorded));
        self.append(declaration, deploys, statuses, &failure).await
    }
}

/// Returns what a host that runs `running`, booted `booted`, and whose profile names `profile`
/// is left with by its last boot and by the switch whose trial is `recorded`. A function of
/// these four values alone, each of which [`Converge::observe`] reads from the disk.
///
/// A boot of the system the host runs, when the profile names another, is the boot loader
/// falling back from the profile's system. An unconfirmed trial of the running system awaits
/// this process's confirmation, and of any other system it is the failure it records: the switch
/// did not complete. A failed trial is its failure. A confirmed trial is settled once the
/// profile names its system; while the host runs the system uncommitted it awaits the switch's
/// commit, and once the host runs another system the switch did not commit it.
fn observed(
    running: &System,
    booted: &System,
    profile: &System,
    recorded: Option<&Status>,
) -> Observed {
    let mut observed = Observed {
        committed: running == profile || running == booted,
        ..Observed::default()
    };
    if booted == running && profile != booted {
        let fallback = "the boot loader fell back from it to";
        let failure = format!("{fallback} {booted}: its boots did not complete");
        observed
            .failures
            .push(Status::new(profile.clone(), Err(failure)));
    }
    let Some(recorded) = recorded else {
        return observed;
    };
    let runs = recorded.system == *running;
    match Phase::of(recorded) {
        Phase::Unconfirmed if runs => observed.trial = Some(Trial::Unconfirmed),
        Phase::Unconfirmed | Phase::Failed => observed.failures.push(recorded.clone()),
        Phase::Confirmed if recorded.system == *profile => {}
        Phase::Confirmed if runs => observed.trial = Some(Trial::Uncommitted),
        Phase::Confirmed => observed.failures.push(Status::new(
            recorded.system.clone(),
            Err(UNCOMMITTED.to_owned()),
        )),
    }
    observed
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
    use std::collections::{BTreeMap, BTreeSet};
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use identity::{Name, SecretKey};
    use iroh::endpoint::presets;
    use iroh::{Endpoint, RelayMode};
    use log::server::Server;
    use protocol::{Roles, Topology};

    use super::*;

    /// Returns the system at a store path named `name`.
    fn named(name: &str) -> System {
        let path = format!("/nix/store/{}-{name}", "a".repeat(32));
        System::from(path.parse::<StorePath>().expect("a store path"))
    }

    // Each observation of a host's links and its trial is settled one way: a boot the boot
    // loader fell back to and a switch that failed, went unconfirmed or went uncommitted are
    // failures to append; a trial of the running system awaits its confirmation, then its
    // commit; and the running system is committed once the profile names it or the host
    // booted it.
    #[test]
    fn observation_settles_each_boot_and_trial() {
        let (old, new) = (named("old"), named("new"));
        let failed = Status::new(new.clone(), Err("exit 1".to_owned()));
        let uncommitted = Status::new(new.clone(), Err(UNCOMMITTED.to_owned()));
        let (unconfirmed, confirmed) = (switch::unconfirmed(&new), switch::confirmed(&new));
        let observation = |committed, failures: &[&Status], trial| Observed {
            committed,
            failures: failures.iter().copied().cloned().collect(),
            trial,
        };

        // A host that runs the system it booted and its profile names.
        assert_eq!(
            observed(&old, &old, &old, None),
            observation(true, &[], None)
        );
        // The boot loader fell back from the profile's system.
        let fallen = observed(&old, &old, &new, None);
        assert!(fallen.committed && fallen.trial.is_none());
        assert_eq!(fallen.failures.len(), 1);
        assert_eq!(fallen.failures[0].system, new);
        // A trial under way: activated, and neither confirmed nor committed.
        assert_eq!(
            observed(&new, &old, &old, Some(&unconfirmed)),
            observation(false, &[], Some(Trial::Unconfirmed))
        );
        // A reboot during the trial: the host runs the system from before it.
        assert_eq!(
            observed(&old, &old, &old, Some(&unconfirmed)),
            observation(true, &[&unconfirmed], None)
        );
        // A failed switch, back on the system from before it, and one whose way back failed.
        assert_eq!(
            observed(&old, &old, &old, Some(&failed)),
            observation(true, &[&failed], None)
        );
        assert_eq!(
            observed(&new, &old, &old, Some(&failed)),
            observation(false, &[&failed], None)
        );
        // A confirmed trial the switch is yet to commit, as one whose unit was killed leaves it.
        assert_eq!(
            observed(&new, &old, &old, Some(&confirmed)),
            observation(false, &[], Some(Trial::Uncommitted))
        );
        // A reboot before the commit: the system was confirmed and never committed.
        assert_eq!(
            observed(&old, &old, &old, Some(&confirmed)),
            observation(true, &[&uncommitted], None)
        );
        // A committed trial: the profile names the system.
        assert_eq!(
            observed(&new, &old, &new, Some(&confirmed)),
            observation(true, &[], None)
        );
    }

    /// A host in a temporary directory: its links, each to a store path of this machine, its
    /// state directory, the program that stands for `systemd-run`, and its log.
    struct Fixture {
        dir: tempfile::TempDir,
        server: Server,
        host: Id<Host>,
    }

    impl Fixture {
        /// Returns a host that runs `running`, and booted and has committed `old`.
        fn new(running: &Path, old: &Path) -> Fixture {
            let dir = tempfile::tempdir().expect("a directory");
            for name in ["state", "log"] {
                fs_err::create_dir(dir.path().join(name)).expect("a directory");
            }
            for (link, target) in [("current", running), ("booted", old), ("profile", old)] {
                symlink(target, dir.path().join(link)).expect("a link");
            }
            let started = dir.path().join("systemd-run");
            let script = format!("#!/bin/sh\necho \"$@\" >> {}.calls\n", started.display());
            fs_err::write(&started, script).expect("a script");
            let mode = std::fs::Permissions::from_mode(0o755);
            fs_err::set_permissions(&started, mode).expect("an executable");
            let server = Server::open(dir.path().join("log"), |_: &EndpointId, _: &str| true);
            let key = SecretKey::from_bytes(&[1; 32]).public();
            Fixture {
                dir,
                server: server.expect("a log"),
                host: key.to_string().parse().expect("an id"),
            }
        }

        fn state(&self) -> PathBuf {
            self.dir.path().join("state")
        }

        fn log(&self) -> Log {
            self.server.client(self.host.into())
        }

        /// Returns the converge task of this host, as its process makes it at its start, with
        /// `commit` as the longest a confirmed trial takes to commit.
        async fn converge(&self, commit: Duration) -> Converge {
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
            };
            let installer = Installer::new(endpoint, None);
            let converge = Converge::new(self.host, &self.log(), installer, self.state(), paths);
            Converge {
                commit,
                ..converge.expect("the host observed")
            }
        }

        /// Appends a `Declaration` that names this host and builds nothing, and returns its
        /// record: the log's first, as on a cluster.
        async fn declaration(&self) -> Record<Declaration> {
            let name: Name = "host".parse().expect("a name");
            let roles = Roles {
                log: name.clone(),
                object: BTreeSet::new(),
                builder: Vec::new(),
            };
            let hosts = BTreeMap::from([(name, self.host)]);
            let payload = Declaration {
                topology: Topology::new(hosts, roles).expect("a topology"),
                builds: BTreeMap::new(),
            };
            let author = SecretKey::from_bytes(&[9; 32]).public();
            let appended = self.server.client(author).writer().append(&payload).await;
            Record {
                offset: appended.expect("the declaration"),
                time: "2026-11-18T09:00:00Z".parse().expect("a time"),
                author,
                payload,
            }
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

    // A trial the switch never commits, as when its unit is killed after its reload: the process
    // records the confirmation once it reaches the log, waits the commit's bound, and appends the
    // system's failure. The log holds no successful `Status` of a system nobody committed, and
    // a second reconcile appends nothing more.
    #[tokio::test]
    async fn confirmed_trial_the_switch_never_commits_is_a_failed_status() {
        let (old, new) = systems();
        let host = Fixture::new(&new, &old);
        let running = system(&new).expect("a system");
        switch::record(&host.state(), &switch::unconfirmed(&running)).expect("a trial");
        let mut converge = host.converge(Duration::from_secs(1)).await;
        let declaration = host.declaration().await;
        let deploys = host.log().fold(Deploys::insert).await.expect("the fold");
        let mut statuses = host.log().fold(Statuses::insert).await.expect("the fold");

        for _ in 0..2 {
            let reported = converge.report(&declaration, &deploys, &mut statuses);
            reported.await.expect("the report");
            assert_eq!(
                switch::trial(&host.state()).expect("a trial"),
                Some(switch::confirmed(&running)),
                "the confirmation is a record the switch reads"
            );
            let uncommitted = Status::new(running.clone(), Err(UNCOMMITTED.to_owned()));
            assert_eq!(host.statuses().await, [uncommitted]);
        }
    }

    // A committed trial, as the switch's reload after its commit finds it: the process removes
    // the trial and appends the successful `Status` of the system.
    #[tokio::test]
    async fn committed_trial_is_removed_and_its_system_reported() {
        let (old, new) = systems();
        let host = Fixture::new(&new, &old);
        let running = system(&new).expect("a system");
        switch::record(&host.state(), &switch::confirmed(&running)).expect("a trial");
        fs_err::remove_file(host.dir.path().join("profile")).expect("the profile");
        symlink(&new, host.dir.path().join("profile")).expect("a link");
        let mut converge = host.converge(Duration::from_secs(1)).await;
        let declaration = host.declaration().await;
        let deploys = host.log().fold(Deploys::insert).await.expect("the fold");
        let mut statuses = host.log().fold(Statuses::insert).await.expect("the fold");

        let reported = converge.report(&declaration, &deploys, &mut statuses);
        reported.await.expect("the report");
        assert_eq!(switch::trial(&host.state()).expect("no trial"), None);
        assert_eq!(host.statuses().await, [Status::new(running, Ok(()))]);
    }

    // A trial that fails to record, as on a full disk: the unit converge started waits for a
    // record that never comes and activates nothing, and the process appends the switch's failed
    // `Status`, which holds the switch until the next `Deploy`.
    #[tokio::test]
    async fn trial_that_fails_to_record_is_a_failed_status() {
        let (old, new) = systems();
        let host = Fixture::new(&old, &old);
        let target = system(&new).expect("a system");
        let mut converge = host.converge(Duration::from_secs(1)).await;
        let declaration = host.declaration().await;
        let deploys = host.log().fold(Deploys::insert).await.expect("the fold");
        let mut statuses = host.log().fold(Statuses::insert).await.expect("the fold");
        let mode = std::fs::Permissions::from_mode(0o555);
        fs_err::set_permissions(host.state(), mode).expect("a directory nothing is written in");

        let switched = converge.switch(&target, &declaration, &deploys, &mut statuses);
        switched.await.expect("the switch's failure is appended");
        let calls = fs_err::read_to_string(host.dir.path().join("systemd-run.calls"));
        assert_eq!(calls.expect("the unit was started").lines().count(), 1);
        let appended = host.statuses().await;
        assert_eq!(appended.len(), 1, "{appended:?}");
        assert_eq!(appended[0].system, target);
        let failure = appended[0].result.as_ref().expect_err("a failed switch");
        assert!(failure.contains("recording the trial"), "{failure}");
        let held = statuses.borrow();
        assert!(!held.missing(host.host, &appended[0], Offset::default()));
    }
}
