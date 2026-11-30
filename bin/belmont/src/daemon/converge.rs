//! [`Converge`]: every host moves itself to the system the newest `Declaration` names for it, and
//! reports the system it runs.
//!
//! The process observes what the host's boot and its last switch left ([`observed`]) at its
//! start, on each reload, and once a switch has ended without one. The observation reads the
//! links to the system the host runs, the system it booted and the system its profile names
//! ([`Paths`]), the trial the state directory records, and whether a switch runs, whose trial it
//! then leaves to the switch but for its confirmation. Each reconcile runs once the newest
//! `Declaration` names this host, whose log then takes its `Status`. It appends each failure the
//! log is missing and removes the trial it settled, confirms an unconfirmed trial of the system it
//! runs once a new fold of the log resolves, and appends the `Status` of the system the host runs
//! once that system is committed. While a switch runs it waits for it. It
//! then reads `Deploys::switch` for the system the host has committed: when that names a system,
//! it installs the system's closure, starts `belmont switch` through the platform's [`Switch`],
//! and records the trial the switch waits for.

use std::convert::Infallible;
use std::path::PathBuf;

use anyhow::{Context as _, Result};
use identity::{Format as _, Host, Id};
use log::{Log, Record, Writer};
use nix::System;
use protocol::{Closure, Declaration, Declarations, Deploys, Status, Statuses};
use tokio::signal::unix::Signal;
use tokio::sync::watch;
use tracing::{info, warn};

use crate::daemon::backoff::Backoff;
use crate::daemon::install::{self, Installer};
use crate::daemon::platform::Paths;
use crate::daemon::platform::switch::Launcher;
use crate::daemon::serve::{daemon, folded};
use crate::daemon::trial::{self, POLL, Phase, Trial};

/// The platform's switch: how converge starts `belmont switch` apart from the host process, so it
/// outlives a restart of the process its activation causes, and asks whether one runs. Each
/// platform's `switch::Launcher` implements it: a transient systemd unit on Linux, a process
/// group holding a lock in the state directory on macOS.
pub(crate) trait Switch {
    /// Returns the platform's switch for the state directory `state`, which holds the trial.
    fn new(state: PathBuf) -> Self;

    /// Starts `belmont switch <system>`, and returns once the platform holds it running.
    ///
    /// # Errors
    ///
    /// The switch failing to start, and another switch running.
    async fn start(&self, system: &System) -> Result<()>;

    /// Returns whether a switch runs.
    ///
    /// # Errors
    ///
    /// The platform failing to answer.
    async fn running(&self) -> Result<bool>;
}

/// The converge task: this host, the paths it reads the host from, the platform's switch, the
/// state directory that records a switch's trial, its writer of `Status`, how it installs a
/// closure, and the log it confirms a trial against; then what it observed: the system the host
/// runs and the system it has committed, the failures to report, the trial to confirm, and the
/// bytes of the trial this observation settled.
#[derive(Debug)]
pub(crate) struct Converge {
    host: Id<Host>,
    paths: Paths,
    switch: Launcher,
    state: PathBuf,
    writer: Writer<Status>,
    installer: Installer,
    log: Log,
    running: System,
    committed: System,
    failures: Vec<Status>,
    confirm: Option<Trial>,
    settled: Option<Vec<u8>>,
}

/// What a host's last boot and switch left for its process to settle.
#[derive(Debug, PartialEq, Eq)]
struct Observed {
    /// The system the host has committed: the one it runs, once its profile names it, the host
    /// booted it, or the profile names the system of a failed switch; otherwise the one its
    /// profile names.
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
    /// reading the host from `paths`, and recording a switch's trial in `state`. The task
    /// observes the host as it starts to run.
    ///
    /// # Errors
    ///
    /// The link to the system the host runs failing to read.
    pub(crate) fn new(
        host: Id<Host>,
        log: &Log,
        installer: Installer,
        state: PathBuf,
        paths: Paths,
    ) -> Result<Self> {
        let running = System::from_link(&paths.current)?;
        Ok(Converge {
            host,
            paths,
            switch: Launcher::new(state.clone()),
            state,
            writer: log.writer(),
            installer,
            log: log.clone(),
            committed: running.clone(),
            running,
            failures: Vec::new(),
            confirm: None,
            settled: None,
        })
    }

    /// Reads the host's links, the trial its state directory records and whether a switch runs,
    /// and holds what [`observed`] makes of them. A trial that fails to decode is read as such,
    /// with the reason.
    ///
    /// # Errors
    ///
    /// A link or the trial's file failing to read, and the platform failing to answer whether a
    /// switch runs.
    async fn observe(&mut self) -> Result<()> {
        let switching = self.switching().await?;
        let running = System::from_link(&self.paths.current)?;
        let booted = System::from_link(&self.paths.booted)?;
        let profile = System::from_link(&self.paths.profile)?;
        let bytes = trial::read(&self.state)?;
        let recorded = bytes.as_deref().map(|bytes| {
            Trial::decode(bytes).map_err(|error| format!("{:#}", anyhow::Error::from(error)))
        });
        let machine = Machine {
            running: &running,
            booted: &booted,
            profile: &profile,
            switching,
        };
        let observed = observed(&machine, recorded);
        self.running = running;
        self.committed = observed.committed;
        self.failures.extend(observed.failures);
        self.confirm = observed.confirm;
        self.settled = bytes.filter(|_| observed.settled);
        Ok(())
    }

    /// Observes the host, then reconciles on each change of the folds, and observes the host again
    /// on each of `hangups`, which a switch's reload of the process sends once it activated a
    /// system, committed it, or went back from it. A hangup ends the reconcile or the wait under
    /// way, so a trial is confirmed while an installation is still running or a failed reconcile
    /// backs off.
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
        self.observe().await?;
        loop {
            let reconciles =
                self.reconciles(&mut backoff, &mut declarations, &mut deploys, &mut statuses);
            tokio::select! {
                ended = reconciles => return ended,
                _ = hangups.recv() => {}
            }
            self.observe().await?;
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
    /// A switch's reload of this process ends the reconcile, so the wait for a switch ends by
    /// itself only when the switch ended without its reload: killed, or failing to reload. What it
    /// left is then read as at any observation. A host left on a system it has not committed is
    /// therefore switched to its target again, unless that switch failed.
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
        if declaration.payload.topology().name(self.host).is_none() {
            return Ok(());
        }
        loop {
            self.report(&declaration, deploys, statuses).await?;
            if self.switching().await? {
                while self.switching().await? {
                    tokio::time::sleep(POLL).await;
                }
                self.observe().await?;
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

    /// Returns whether a switch runs ([`Switch::running`]).
    ///
    /// # Errors
    ///
    /// What [`Switch::running`] returns.
    async fn switching(&self) -> Result<bool> {
        self.switch.running().await
    }

    /// Settles what the process observed, each append once the status fold holds the one before.
    ///
    /// It appends each failure the log is missing, and removes the trial the observation settled
    /// while the state directory still holds it. It confirms a trial: a new fold of the `status`
    /// topic resolves once this process has read the log's history, so the system reached the
    /// log, and while the host still runs the system the trial is recorded as confirmed, which
    /// the switch commits on. It appends the `Status` of the system the host runs once the host
    /// has committed it.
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
            if System::from_link(&self.paths.current)? != self.running {
                return Ok(());
            }
            trial::record(&self.state, &trial.with(Phase::Confirmed))?;
            info!(system = %self.running, "confirmed");
            self.confirm = None;
        }
        if self.committed != self.running || System::from_link(&self.paths.current)? != self.running
        {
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

    /// Starts the switch to `system` ([`Switch::start`]), then records the trial the switch waits
    /// for. A trial that fails to record is that switch's failure: the switch activates nothing,
    /// and the failed `Status` is appended, so the switch waits for the next `Deploy`.
    async fn switch(
        &mut self,
        system: &System,
        declaration: &Record<Declaration>,
        deploys: &watch::Receiver<Deploys>,
        statuses: &mut watch::Receiver<Statuses>,
    ) -> Result<()> {
        self.switch.start(system).await?;
        let Err(error) = trial::record(&self.state, &Trial::new(system.clone())) else {
            return Ok(());
        };
        warn!(%system, error = format!("{error:#}"), "recording the trial");
        let unrecorded = format!("recording the trial of the switch: {error:#}");
        let failure = Status::new(system.clone(), Err(unrecorded));
        self.append(declaration, deploys, statuses, &failure).await
    }
}

/// What [`observed`] reads of the machine: the system the host runs, the system it booted and
/// the system its profile names, and whether a switch runs.
#[derive(Debug, Clone, Copy)]
struct Machine<'a> {
    running: &'a System,
    booted: &'a System,
    profile: &'a System,
    switching: bool,
}

/// Returns what `machine`'s last boot and the switch whose trial is `recorded`, or failed to
/// decode for the reason given, leave the host to settle. A function of these values alone, each
/// of which [`Converge::observe`] reads.
///
/// A boot of the system the host runs, when the profile names another, is the boot loader
/// falling back from the profile's system. An unconfirmed trial of the running system awaits
/// this process's confirmation. While a switch runs, its trial is otherwise left for the switch:
/// the process observes again once the switch has ended. Once no switch runs, an unconfirmed
/// trial of any other system is a switch that did not complete, and a failed trial is its
/// failure. A confirmed trial is settled once the profile names its system; while the host runs
/// the system uncommitted its switch has ended before its commit, which converge tells apart;
/// and once the host runs another system the switch did not commit it. A trial that failed to
/// decode is a failure of the system the host runs, which names no switch.
///
/// The host has committed the system it runs once the profile names it or the host booted it,
/// and otherwise the system the profile names, unless that is the system of the failed trial:
/// a switch that sets the profile before it activates, as on macOS, and is cut short between
/// the two, has committed nothing.
fn observed(machine: &Machine<'_>, recorded: Option<Result<Trial, String>>) -> Observed {
    let Machine {
        running,
        booted,
        profile,
        switching,
    } = *machine;
    let mut observed = Observed {
        committed: running.clone(),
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
    let failed = match recorded {
        None => None,
        Some(Err(error)) => {
            let unread = format!("the trial failed to read: {error}");
            observed
                .failures
                .push(Status::new(running.clone(), Err(unread)));
            observed.settled = true;
            None
        }
        Some(Ok(trial)) => {
            let runs = trial.system == *running;
            match trial.phase {
                Phase::Unconfirmed if runs => {
                    observed.confirm = Some(trial);
                    None
                }
                _ if switching => None,
                Phase::Confirmed if trial.system == *profile => {
                    observed.settled = true;
                    None
                }
                Phase::Confirmed if runs => None,
                Phase::Unconfirmed | Phase::Confirmed | Phase::Failed(_) => {
                    observed.failures.push(trial.failure());
                    observed.settled = true;
                    Some(trial.system)
                }
            }
        }
    };
    let committed = running == profile || running == booted || failed.as_ref() == Some(profile);
    if !committed {
        observed.committed = profile.clone();
    }
    observed
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    use std::path::Path;

    use identity::{EndpointId, Name, SecretKey};
    use iroh::endpoint::presets;
    use iroh::{Endpoint, RelayMode};
    use log::server::Server;
    use nix::StorePath;
    use protocol::{Build, Deploy, Roles, Topology};

    use super::*;

    /// Returns the system at a store path named `name`.
    fn named(name: &str) -> System {
        let path = format!("/nix/store/{}-{name}", "a".repeat(32));
        nix::test_utils::system(path.parse::<StorePath>().expect("a store path"))
    }

    // Each observation of a host's links and its trial is settled one way. A boot the boot
    // loader fell back to, and a switch that failed, was cut short, or went uncommitted before a
    // reboot, are failures to append. A trial of the running system awaits its confirmation, and
    // once confirmed, its commit. The host has committed the system it runs once the profile
    // names it or the host booted it, and until then the one its profile names. A trial that
    // fails to decode is a failure of its own. While a switch runs, its trial awaits only its
    // confirmation. A switch cut short after it set the profile has committed nothing.
    #[test]
    fn observation_settles_each_boot_and_trial() {
        let (old, new) = (named("old"), named("new"));
        let at = |running, booted, profile| Machine {
            running,
            booted,
            profile,
            switching: false,
        };
        let switching = |running, booted, profile| Machine {
            switching: true,
            ..at(running, booted, profile)
        };
        let unconfirmed = Trial::new(new.clone());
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
            observed(&at(&old, &old, &old), None),
            observation(&old, &[], None, false)
        );
        // The boot loader fell back from the profile's system.
        let fallen = observed(&at(&old, &old, &new), None);
        assert_eq!((&fallen.committed, fallen.settled), (&old, false));
        assert_eq!(fallen.failures.len(), 1);
        assert_eq!(fallen.failures[0].system, new);
        // A trial under way: activated, and neither confirmed nor committed.
        assert_eq!(
            observed(&at(&new, &old, &old), recorded(&unconfirmed)),
            observation(&old, &[], Some(&unconfirmed), false)
        );
        // A reboot during the trial, or a switch cut short before it activated the system.
        assert_eq!(
            observed(&at(&old, &old, &old), recorded(&unconfirmed)),
            observation(&old, &[&unconfirmed], None, true)
        );
        // A failed switch, back on the system from before it, and one whose way back failed.
        assert_eq!(
            observed(&at(&old, &old, &old), recorded(&failed)),
            observation(&old, &[&failed], None, true)
        );
        assert_eq!(
            observed(&at(&new, &old, &old), recorded(&failed)),
            observation(&old, &[&failed], None, true)
        );
        // A confirmed trial whose switch is committing, or was killed before it committed.
        assert_eq!(
            observed(&at(&new, &old, &old), recorded(&confirmed)),
            observation(&old, &[], None, false)
        );
        // A reboot before the commit: the system was confirmed and never committed.
        assert_eq!(
            observed(&at(&old, &old, &old), recorded(&confirmed)),
            observation(&old, &[&confirmed], None, true)
        );
        // A committed trial: the profile names the system.
        assert_eq!(
            observed(&at(&new, &old, &new), recorded(&confirmed)),
            observation(&new, &[], None, true)
        );
        // A switch under way: its trial is the switch's until it ends, bar its confirmation.
        assert_eq!(
            observed(&switching(&old, &new, &new), recorded(&unconfirmed)),
            observation(&new, &[], None, false)
        );
        assert_eq!(
            observed(&switching(&old, &old, &old), recorded(&failed)),
            observation(&old, &[], None, false)
        );
        assert_eq!(
            observed(&switching(&new, &old, &old), recorded(&unconfirmed)),
            observation(&old, &[], Some(&unconfirmed), false)
        );
        // A switch cut short once it set the profile and before it activated, on a host that
        // boots its profile: the host has committed the system it runs.
        assert_eq!(
            observed(&at(&old, &new, &new), recorded(&unconfirmed)),
            observation(&old, &[&unconfirmed], None, true)
        );
        // A trial that fails to decode.
        let unread = observed(&at(&old, &old, &old), Some(Err("a version".into())));
        assert_eq!((&unread.committed, unread.settled), (&old, true));
        assert_eq!(unread.failures.len(), 1);
        assert_eq!(unread.failures[0].system, old);
    }

    /// A host in a temporary directory: its links, each to a store path of this machine, its
    /// state directory, the programs that stand for `systemd-run` and `systemctl` on Linux, and
    /// its log.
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

        fn log(&self) -> Log {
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
            };
            let installer = Installer::new(endpoint, None);
            let converge = Converge::new(self.host, &self.log(), installer, self.state(), paths);
            let mut converge = converge.expect("the host's links");
            #[cfg(target_os = "linux")]
            {
                converge.switch = converge
                    .switch
                    .programs(path("systemd-run"), path("systemctl"));
            }
            converge.observe().await.expect("the host observed");
            converge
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
                derivation: nix::test_utils::derivation(
                    drv_path.parse().expect("a store path"),
                    target.store_path().clone(),
                ),
                closure: Closure::from(*iroh_blobs::Hash::new(b"derivation").as_bytes()),
                builder: Some(self.host),
            };
            let hosts = BTreeMap::from([(name, self.host)]);
            let payload = Declaration::new(
                Topology::new(hosts, roles, BTreeMap::new()).expect("a topology"),
                BTreeMap::from([(self.host, build)]),
            )
            .expect("a declaration");
            let author = self.process.id();
            let appended = self
                .server
                .client(&self.process)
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
                result: Ok(Closure::from(*iroh_blobs::Hash::new(b"system").as_bytes())),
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

    /// Returns two directories this machine's store holds, as the systems of a test.
    fn systems() -> (PathBuf, PathBuf) {
        let mut held = fs_err::read_dir("/nix/store")
            .expect("this machine's store")
            .map(|entry| entry.expect("an entry").path())
            .filter(|path| path.is_dir() && path.to_string_lossy().parse::<StorePath>().is_ok());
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
        let running = System::from_link(&new).expect("a system");
        let unconfirmed = Trial::new(running.clone());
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
        converge.observe().await.expect("the host observed");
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
        let running = System::from_link(&new).expect("a system");
        let confirmed = Trial::new(running.clone()).with(Phase::Confirmed);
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

    // A trial that fails to decode is a failed `Status` of the system the host runs and is
    // removed: the process starts, and its next switch records a trial of its own.
    #[tokio::test]
    async fn trial_that_fails_to_decode_is_a_failed_status() {
        let (old, _) = systems();
        let host = Fixture::new(&old, &old).await;
        let running = System::from_link(&old).expect("a system");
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
    // `Status`, which holds the switch until the next `Deploy`. The switch is started through
    // the program standing for `systemd-run`.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn trial_that_fails_to_record_is_a_failed_status() {
        let (old, new) = systems();
        let host = Fixture::new(&old, &old).await;
        let target = System::from_link(&new).expect("a system");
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
