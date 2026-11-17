//! [`Converge`]: every host moves itself to the system its newest successful `Deploy` names, and
//! reports the system it runs.
//!
//! At the start, the process appends each `Status` the log is missing: the system it runs, and
//! the failure a switch left in the state directory. Each pass then reads `protocol::switch`:
//! when it names a system, the pass installs its closure and starts `belmont-nixos switch` as the
//! transient unit `belmont-switch.service`, which ends by restarting this process.

use std::convert::Infallible;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use identity::{Host, Id};
use log::Log;
use nix::{Daemon, StorePath, System};
use protocol::{Declaration, Deploys, Newest, Status, Statuses};
use tokio::process::Command;
use tokio::sync::watch;
use tracing::info;

use super::install::Installer;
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

/// The converge part: this host, the log it appends `Status` to, how it installs a closure, and
/// the state directory a switch leaves its failure in.
#[derive(Debug)]
pub(crate) struct Converge {
    /// This host.
    pub(crate) host: Id<Host>,
    /// The log.
    pub(crate) log: Log,
    /// How a system's closure is installed.
    pub(crate) installer: Installer,
    /// The state directory.
    pub(crate) state: PathBuf,
}

impl Converge {
    /// Reports the system the host runs and a switch's failure, then converges on each change of
    /// the folds.
    ///
    /// # Errors
    ///
    /// The running system unreadable, a `Status` failing to append, and a fold ending.
    pub(crate) async fn run(
        self,
        declarations: watch::Receiver<Newest<Declaration>>,
        mut deploys: watch::Receiver<Deploys>,
        mut statuses: watch::Receiver<Statuses>,
    ) -> Result<Infallible> {
        let running = System::from(
            fs_err::read_link(CURRENT_SYSTEM)?
                .to_string_lossy()
                .parse::<StorePath>()?,
        );
        self.report(&running, &deploys, &mut statuses).await?;
        let mut backoff = Backoff::default();
        loop {
            let passed = self
                .pass(&running, &declarations, &deploys, &statuses)
                .await;
            let changed = async {
                tokio::select! {
                    changed = deploys.changed() => changed,
                    changed = statuses.changed() => changed,
                }
                .context("a fold ended")
            };
            backoff.next("converge", passed, changed).await?;
        }
    }

    /// Installs the system `protocol::switch` names, if any, and starts the switch to it.
    async fn pass(
        &self,
        running: &System,
        declarations: &watch::Receiver<Newest<Declaration>>,
        deploys: &watch::Receiver<Deploys>,
        statuses: &watch::Receiver<Statuses>,
    ) -> Result<()> {
        let target =
            protocol::switch(&deploys.borrow(), &statuses.borrow(), self.host, running).cloned();
        let Some((system, closure)) = target else {
            return Ok(());
        };
        let providers = self.installer.providers(&declarations.borrow(), None);
        let mut daemon = Daemon::connect().await?;
        self.installer
            .install(system.store_path(), closure, providers, &mut daemon)
            .await?;
        start(&system).await
    }

    /// Appends each `Status` the log is missing: the system the host runs, and the failure a
    /// switch left, which is removed once appended. Returns once the fold holds each.
    async fn report(
        &self,
        running: &System,
        deploys: &watch::Receiver<Deploys>,
        statuses: &mut watch::Receiver<Statuses>,
    ) -> Result<()> {
        let mut writer = self.log.writer::<Status>().await?;
        let runs = Status {
            system: running.clone(),
            result: Ok(()),
        };
        let failure = switch::failure(&self.state)?;
        for status in failure.iter().chain([&runs]) {
            if !protocol::missing(&deploys.borrow(), &statuses.borrow(), self.host, status) {
                continue;
            }
            let offset = writer.append(status).await?;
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
