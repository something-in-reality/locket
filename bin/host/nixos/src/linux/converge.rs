//! [`Converge`]: every host moves itself to the system the newest `Declaration` names for it, and
//! reports the system it runs.
//!
//! The process observes at its start, and on each reload of its unit, what the host's boot and its
//! last switch left: a trial of another system than the one it runs is that switch's failure, and
//! a boot of another system than the system profile names is the boot loader falling back from
//! the profile's system. Each reconcile runs once the newest `Declaration` names this host, whose
//! log then takes its `Status`. It appends each failure the log is missing, confirms a trial of
//! the system it runs once a new fold of the log resolves, by removing the trial, and appends the
//! `Status` of the system the host runs. It then reads `Deploys::switch`: when that names a
//! system, it installs the system's closure and starts `belmont-nixos switch` as the transient
//! unit `belmont-switch.service`.

use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use identity::{EndpointId, Host, Id};
use log::{Log, Offset, Record, Writer};
use nix::{Daemon, StorePath, System};
use protocol::{Declaration, Deploys, Status, Statuses};
use tokio::process::Command;
use tokio::signal::unix::Signal;
use tokio::sync::watch;
use tracing::info;

use super::Declarations;
use super::backoff::Backoff;
use super::install::{self, Installer};
use super::switch;

/// The link to the system the host runs.
const CURRENT_SYSTEM: &str = "/run/current-system";

/// The link to the system the host booted.
const BOOTED_SYSTEM: &str = "/run/booted-system";

/// The system profile, which names the boot loader's default.
const PROFILE: &str = "/nix/var/nix/profiles/system";

/// The transient unit a switch runs as.
const UNIT: &str = "belmont-switch";

/// The longest `systemd-run` takes to start the switch.
const START: Duration = Duration::from_secs(30);

/// The longest the status fold takes to hold a `Status` this host appended.
const FOLDED: Duration = Duration::from_mins(1);

/// The converge task: this host, the system it runs, its writer of `Status`, how it installs a
/// closure, the state directory a switch records its trial in, the failures to report, and the
/// trial it observed.
#[derive(Debug)]
pub(crate) struct Converge {
    host: Id<Host>,
    running: System,
    writer: Writer<Status>,
    installer: Installer,
    state: PathBuf,
    failures: Vec<Status>,
    trial: Option<Status>,
    log: Log,
}

impl Converge {
    /// Returns the converge task of `host`, appending to `log`, installing with `installer`, and
    /// reading a switch's trial from `state`.
    ///
    /// # Errors
    ///
    /// What [`observe`] returns.
    pub(crate) fn new(
        host: Id<Host>,
        log: &Log,
        installer: Installer,
        state: PathBuf,
    ) -> Result<Self> {
        let (running, failures, trial) = observe(&state)?;
        Ok(Converge {
            host,
            running,
            writer: log.writer(),
            installer,
            state,
            failures,
            trial,
            log: log.clone(),
        })
    }

    /// Reconciles on each change of the folds, and observes the host again on each of `hangups`,
    /// which a reload of the unit sends after a switch activates a system. A hangup ends the
    /// reconcile under way, so a trial is confirmed while an installation is still running.
    ///
    /// # Errors
    ///
    /// A fold ending, and what [`observe`] returns.
    pub(crate) async fn run(
        mut self,
        mut declarations: Declarations,
        mut deploys: watch::Receiver<Deploys>,
        mut statuses: watch::Receiver<Statuses>,
        mut hangups: Signal,
    ) -> Result<Infallible> {
        let mut backoff = Backoff::default();
        loop {
            let reconciled = tokio::select! {
                reconciled = self.reconcile(&declarations, &deploys, &mut statuses) => {
                    Some(reconciled)
                }
                _ = hangups.recv() => None,
            };
            let mut hungup = reconciled.is_none();
            if let Some(reconciled) = reconciled {
                let changed = async {
                    tokio::select! {
                        changed = declarations.changed() => changed.context("a fold ended"),
                        changed = deploys.changed() => changed.context("a fold ended"),
                        changed = statuses.changed() => changed.context("a fold ended"),
                        _ = hangups.recv() => {
                            hungup = true;
                            Ok(())
                        }
                    }
                };
                backoff.next("converge", reconciled, changed).await?;
            }
            if hungup {
                let (running, failures, trial) = observe(&self.state)?;
                info!(%running, "observed the host again");
                self.running = running;
                self.failures.extend(failures);
                self.trial = trial;
            }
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
        let providers = install::providers(Some(&declaration), None);
        let mut daemon = Daemon::connect().await?;
        let install = self
            .installer
            .install(system.store_path(), closure, providers, &mut daemon);
        let mut newest = declarations.clone();
        let undeclared = newest.wait_for(|newest| {
            let build = newest
                .as_ref()
                .and_then(|newest| newest.payload.build(self.host));
            build.is_none_or(|(build, _)| build.system() != system)
        });
        tokio::select! {
            installed = install => installed?,
            _ = undeclared => {
                info!(%system, "the newest declaration names another system; leaving the installation");
                return Ok(());
            }
        }
        start(&system).await
    }

    /// Appends each failure the log is missing; confirms a trial of the running system; then
    /// appends the `Status` of the running system when the log is missing it; each append once
    /// the status fold holds the one before.
    ///
    /// The confirmation is a new fold of the `status` topic, which resolves once this process has
    /// read the log's history: the system reached the log. It then removes the trial, while the
    /// state directory still records that trial and the host still runs its system. The running
    /// system's `Status` is appended while the host still runs it, so a switch that returned to
    /// the system before while this process waited on the log leaves no `Status` of its trial.
    async fn report(
        &mut self,
        declaration: &Record<Declaration>,
        deploys: &watch::Receiver<Deploys>,
        statuses: &mut watch::Receiver<Statuses>,
    ) -> Result<()> {
        let failed = self
            .trial
            .iter()
            .filter(|trial| !switch::awaits_confirmation(trial, &self.running));
        let failures: Vec<Status> = self.failures.iter().chain(failed).cloned().collect();
        for status in &failures {
            self.append(declaration, deploys, statuses, status).await?;
        }
        self.failures.clear();
        if let Some(trial) = self.trial.take() {
            let confirms = switch::awaits_confirmation(&trial, &self.running);
            if confirms {
                self.log.fold(|(): &mut (), _: Record<Status>| {}).await?;
            }
            let runs = !confirms || system(CURRENT_SYSTEM)? == self.running;
            if runs && switch::trial(&self.state)?.as_ref() == Some(&trial) {
                switch::remove(&self.state)?;
                if confirms {
                    info!(system = %self.running, "confirmed");
                }
            }
        }
        if system(CURRENT_SYSTEM)? != self.running {
            return Ok(());
        }
        let runs = Status {
            system: self.running.clone(),
            result: Ok(()),
        };
        self.append(declaration, deploys, statuses, &runs).await
    }

    /// Appends `status` when the log is missing it, and returns once the status fold holds it.
    async fn append(
        &mut self,
        declaration: &Record<Declaration>,
        deploys: &watch::Receiver<Deploys>,
        statuses: &mut watch::Receiver<Statuses>,
        status: &Status,
    ) -> Result<()> {
        let since = deploys
            .borrow()
            .get(declaration, self.host)
            .filter(|_| {
                declaration
                    .payload
                    .build(self.host)
                    .is_some_and(|(build, _)| build.system() == status.system)
            })
            .map_or(Offset::default(), |deploy| deploy.offset);
        if !statuses.borrow().missing(self.host, status, since) {
            return Ok(());
        }
        let offset = self.writer.append(status).await?;
        info!(system = %status.system, result = ?status.result, %offset, "reported");
        let folded = statuses.wait_for(|statuses| {
            statuses
                .get(self.host)
                .is_some_and(|newest| newest.offset >= offset)
        });
        tokio::time::timeout(FOLDED, folded)
            .await
            .context("the status fold holding the reported status")?
            .context("the status fold ended")?;
        Ok(())
    }
}

/// Returns what the host's boot and its last switch left: the system it runs, the failures of
/// its boot, and the trial the state directory records.
///
/// A trial of the system the host runs that records no failure of its own awaits its
/// confirmation, and any other trial is that switch's failure: of another system, or of the
/// running one when the switch failed and the way back failed too. A boot of the system the host runs, when the
/// system profile names another, is the boot loader falling back from the profile's system.
///
/// # Errors
///
/// The running, booted or profile system unreadable, and the trial unreadable.
fn observe(state: &Path) -> Result<(System, Vec<Status>, Option<Status>)> {
    let running = system(CURRENT_SYSTEM)?;
    let trial = switch::trial(state)?;
    let mut failures = Vec::new();
    let (booted, profile) = (system(BOOTED_SYSTEM)?, system(PROFILE)?);
    if booted == running && profile != booted {
        failures.push(Status {
            system: profile,
            result: Err(format!(
                "the boot loader fell back from it to {booted}: its boots did not complete"
            )),
        });
    }
    Ok((running, failures, trial))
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

/// Starts `belmont-nixos switch <system>` as the transient unit, as `nixos-rebuild` starts
/// `switch-to-configuration`, with this unit's `PATH` and the state directory.
async fn start(system: &System) -> Result<()> {
    let program = std::env::current_exe().context("locating this program")?;
    let mut command = Command::new("systemd-run");
    command
        .arg(format!("--unit={UNIT}"))
        .args(["--collect", "--no-ask-password", "--quiet"])
        .args(["--service-type=exec", "--property=StateDirectory=belmont"])
        .args(["-E", "PATH", "-E", "LOCALE_ARCHIVE", "-E", "NIXOS_NO_CHECK"])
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
