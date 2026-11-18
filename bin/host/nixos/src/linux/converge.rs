//! [`Converge`]: every host moves itself to the system its newest successful `Deploy` names, and
//! reports the system it runs.
//!
//! Each reconcile runs once the newest `Declaration` names this host, whose log then takes its
//! `Status`. It appends each `Status` the log is missing: the system the host runs, and the
//! failure a switch left in the state directory. It then reads `Deploys::switch`: when that names
//! a system, it installs the system's closure and starts `belmont-nixos switch` as the transient
//! unit `belmont-switch.service`, which ends by restarting this process.

use std::convert::Infallible;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use identity::{EndpointId, Host, Id};
use log::{Log, Writer};
use nix::{Daemon, StorePath, System};
use protocol::{Deploys, Status, Statuses};
use tokio::process::Command;
use tokio::sync::watch;
use tracing::info;

use super::Declarations;
use super::install::{self, Installer};
use super::pass::Backoff;
use super::switch;

/// The link to the system the host runs.
const CURRENT_SYSTEM: &str = "/run/current-system";

/// The transient unit a switch runs as.
const UNIT: &str = "belmont-switch";

/// The longest `systemd-run` takes to start the switch.
const START: Duration = Duration::from_secs(30);

/// The longest the status fold takes to hold a `Status` this host appended.
const FOLDED: Duration = Duration::from_mins(1);

/// The converge task: this host, its writer of `Status`, how it installs a closure, and the
/// state directory a switch leaves its failure in.
#[derive(Debug)]
pub(crate) struct Converge {
    host: Id<Host>,
    writer: Writer<Status>,
    installer: Installer,
    state: PathBuf,
}

impl Converge {
    /// Returns the converge task of `host`, appending to `log`, installing with `installer`, and
    /// reading a switch's failure from `state`.
    pub(crate) fn new(host: Id<Host>, log: &Log, installer: Installer, state: PathBuf) -> Self {
        Converge {
            host,
            writer: log.writer(),
            installer,
            state,
        }
    }

    /// Reconciles on each change of the folds.
    ///
    /// # Errors
    ///
    /// The running system unreadable, and a fold ending.
    pub(crate) async fn run(
        mut self,
        mut declarations: Declarations,
        mut deploys: watch::Receiver<Deploys>,
        mut statuses: watch::Receiver<Statuses>,
    ) -> Result<Infallible> {
        let running = System::from(
            fs_err::read_link(CURRENT_SYSTEM)?
                .to_string_lossy()
                .parse::<StorePath>()?,
        );
        let mut backoff = Backoff::default();
        loop {
            let reconciled = self
                .reconcile(&running, &declarations, &deploys, &mut statuses)
                .await;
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

    /// Once the newest `Declaration` names this host, appends each `Status` the log is missing,
    /// then installs the system `Deploys::switch` names, if any, and starts the switch to it.
    async fn reconcile(
        &mut self,
        running: &System,
        declarations: &Declarations,
        deploys: &watch::Receiver<Deploys>,
        statuses: &mut watch::Receiver<Statuses>,
    ) -> Result<()> {
        let declared = declarations.borrow().as_ref().is_some_and(|declaration| {
            let topology = &declaration.payload.topology;
            topology.name(&EndpointId::from(self.host)).is_some()
        });
        if !declared {
            return Ok(());
        }
        self.report(running, deploys, statuses).await?;
        let target = deploys
            .borrow()
            .switch(&statuses.borrow(), self.host, running)
            .cloned();
        let Some((system, closure)) = target else {
            return Ok(());
        };
        let providers = install::providers(declarations.borrow().as_ref(), None);
        let mut daemon = Daemon::connect().await?;
        self.installer
            .install(system.store_path(), closure, providers, &mut daemon)
            .await?;
        start(&system).await
    }

    /// Appends each `Status` the log is missing: the system the host runs, and the failure a
    /// switch left, which is removed once appended. Returns once the fold holds each.
    async fn report(
        &mut self,
        running: &System,
        deploys: &watch::Receiver<Deploys>,
        statuses: &mut watch::Receiver<Statuses>,
    ) -> Result<()> {
        let runs = Status {
            system: running.clone(),
            result: Ok(()),
        };
        let failure = switch::failure(&self.state)?;
        for status in failure.iter().chain([&runs]) {
            if !statuses
                .borrow()
                .missing(&deploys.borrow(), self.host, status)
            {
                continue;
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
        }
        if failure.is_some() {
            switch::reported(&self.state)?;
        }
        Ok(())
    }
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
