//! [`Switch`]: `belmont-nixos switch <system>`, the switch converge starts as a transient systemd
//! unit, so it outlives the restart of the process the activation may cause.
//!
//! A switch tries, then commits, and each step it takes rests on a record it read: the
//! [`Trial`](super::trial::Trial) in the state directory. Converge starts the unit and records
//! the trial as unconfirmed, which is what a reboot during the trial leaves, and the unit
//! activates nothing until it reads that record. It syncs every filesystem, so a reboot keeps the
//! trial and the system's closure, and activates the system with `switch-to-configuration test`,
//! which leaves the system profile and the boot entries alone and restarts `belmont.service` when
//! the system changes its unit. It then reloads the unit, or starts it when it is stopped, and
//! waits a bound to read the trial as confirmed: the host process, restarted or not, records the
//! confirmation once a new fold of the log resolves while it runs the system. A trial that is
//! removed or replaced meanwhile is a failed switch, as one that stays unconfirmed is. A trial
//! recorded at the version before is confirmed the way that version is, by its removal.
//! Confirmed, the unit sets the system profile with `nix-env --set`, installs the boot entry with
//! `switch-to-configuration boot`, as `nixos-rebuild switch` does, and reloads the host process,
//! which then reports the system. Failed, unconfirmed, or confirmed and then failing to commit, it
//! records the failure in place of the trial, activates the system that was running by its store
//! path, and reloads `belmont.service`, whose process appends the failure. A reboot during a
//! trial boots the system profile, which still names the system that was running, and that
//! process appends the failure as well. The process also reads the trial once the unit has
//! ended, so a switch that ends at any step without its reload is settled as what it left.
//!
//! The failure is recorded once, before the way back, whose activation may start the process
//! that reads it: one try yields one failed `Status`. A way back that fails too is logged, and
//! reaches the log as the unit's diagnostics. A failure that cannot be recorded, as on a full
//! disk, joins the switch's error while the way back runs all the same.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use nix::{Profile, StorePath, System};
use tokio::process::Command;
use tracing::{info, warn};

use super::trial::{self, Phase, Trial};
use super::{CURRENT_SYSTEM, SYSTEM_PROFILE, UNIT};

/// The longest converge takes to record the trial of the switch it started.
const RECORD: Duration = Duration::from_secs(10);

/// The longest setting the profile takes.
const PROFILE: Duration = Duration::from_mins(2);

/// The longest `switch-to-configuration` takes.
const ACTIVATE: Duration = Duration::from_mins(10);

/// The longest the reload or start of the host process takes.
const RESTART: Duration = Duration::from_secs(90);

/// How often the switch reads the trial for its next phase, and converge asks whether the
/// switch's unit still runs.
pub(crate) const POLL: Duration = Duration::from_millis(500);

/// The switch to one system.
#[derive(Debug, clap::Args)]
pub(crate) struct Switch {
    /// The toplevel of the system to switch to.
    system: StorePath,
    /// The system profile.
    #[arg(long, default_value = SYSTEM_PROFILE)]
    profile: PathBuf,
    /// The link to the system the host runs.
    #[arg(long, default_value = CURRENT_SYSTEM)]
    current: PathBuf,
    /// The longest the system takes to reach the log once its process has started, in seconds.
    #[arg(long, default_value_t = 90)]
    confirm: u64,
}

impl Switch {
    /// Tries the system once it reads the trial converge recorded for it, and commits it once
    /// the trial is confirmed; when either fails, records the failure in `$STATE_DIRECTORY`,
    /// activates the system that was running and reloads the host process.
    ///
    /// # Errors
    ///
    /// The trial staying unrecorded, in which case nothing is activated; the switch failing or
    /// going unconfirmed, the commit failing, the last reload failing, and `$STATE_DIRECTORY`
    /// missing.
    pub(crate) async fn run(self) -> Result<()> {
        let state = std::env::var_os("STATE_DIRECTORY")
            .map(PathBuf::from)
            .context("expected $STATE_DIRECTORY, the host process's, found none")?;
        let running = fs_err::read_link(&self.current)?;
        let system = System::from(self.system.clone());
        let trial = self
            .unconfirmed(&state)
            .await
            .context("expected the trial converge records, found none: nothing was activated")?;
        info!(%system, running = %running.display(), "trying");
        #[expect(
            clippy::disallowed_methods,
            reason = "the switch syncs every filesystem with sync"
        )]
        let mut sync = Command::new("sync");
        run(&mut sync, PROFILE).await?;
        let tried = match self.try_system(&state, &trial).await {
            Ok(()) => {
                info!(%system, "confirmed");
                self.commit()
                    .await
                    .context("committing the confirmed system")
            }
            Err(error) => Err(error),
        };
        let Err(mut error) = tried else {
            return reload()
                .await
                .context("reloading the host process to report the committed system");
        };
        warn!(%system, error = format!("{error:#}"), "switching back");
        let failed = trial.with(Phase::Failed(format!("{error:#}")));
        if let Err(unrecorded) = trial::record(&state, &failed) {
            error = error.context(format!("recording the failure failed: {unrecorded:#}"));
        }
        if let Err(back) = activate(&running, "test").await {
            let back = format!("{back:#}");
            warn!(running = %running.display(), error = back, "switching back failed");
            error = error.context(format!(
                "switching back to {} failed: {back:#}",
                running.display()
            ));
        }
        if let Err(reload) = reload().await {
            warn!(error = format!("{reload:#}"), "reloading the host process");
        }
        Err(error)
    }

    /// Returns the unconfirmed trial of this system once `state` records it, within [`RECORD`].
    /// Whatever an earlier switch left there, converge replaces.
    async fn unconfirmed(&self, state: &Path) -> Result<Trial> {
        let recorded = async {
            loop {
                let found = trial::recorded(state).ok().flatten();
                let unconfirmed = |trial: &Trial| {
                    *trial.system.store_path() == self.system && trial.phase == Phase::Unconfirmed
                };
                if let Some(trial) = found.filter(unconfirmed) {
                    return trial;
                }
                tokio::time::sleep(POLL).await;
            }
        };
        tokio::time::timeout(RECORD, recorded)
            .await
            .with_context(|| format!("no trial of {} within {RECORD:?}", self.system))
    }

    /// Activates the system, reloads the host process, and waits for `trial`'s confirmation.
    async fn try_system(&self, state: &Path, trial: &Trial) -> Result<()> {
        activate(&PathBuf::from(&self.system), "test").await?;
        reload().await.context("the host process did not serve")?;
        let bound = Duration::from_secs(self.confirm);
        let confirmed = tokio::time::timeout(bound, confirmed(state, trial)).await;
        confirmed
            .with_context(|| format!("the trial stayed unconfirmed for {bound:?}"))
            .flatten()
            .context("the system did not reach the log")
    }

    /// Sets the profile to the system and installs its boot entry. When the boot entry fails to
    /// install, sets the profile back to the system it named.
    async fn commit(&self) -> Result<()> {
        let committed = fs_err::canonicalize(&self.profile)?;
        let committed: StorePath = committed
            .to_str()
            .with_context(|| format!("the profile names {}", committed.display()))?
            .parse()?;
        self.set_profile(&self.system).await?;
        let installed = activate(&PathBuf::from(&self.system), "boot").await;
        if installed.is_err() {
            self.set_profile(&committed).await?;
        }
        installed
    }

    /// Sets the profile to `system` ([`Profile::set`]), within [`PROFILE`].
    async fn set_profile(&self, system: &StorePath) -> Result<()> {
        let profile = Profile::new(&self.profile);
        tokio::time::timeout(PROFILE, profile.set(system))
            .await
            .with_context(|| format!("setting the profile to {system} outlasted {PROFILE:?}"))?
            .with_context(|| format!("setting the profile to {system}"))
    }
}

/// Returns once `trial`, as it was recorded unconfirmed, is confirmed: recorded as confirmed, or
/// for a trial of the version before, removed.
///
/// # Errors
///
/// The trial failing to read, and the trial removed or replaced by another.
async fn confirmed(state: &Path, trial: &Trial) -> Result<()> {
    loop {
        match trial::recorded(state)? {
            Some(found) if found == *trial => {}
            Some(found) if !trial.previous && found == trial.with(Phase::Confirmed) => {
                return Ok(());
            }
            None if trial.previous => return Ok(()),
            found => bail!(
                "expected the trial of {} unconfirmed or confirmed, found {found:?}",
                trial.system
            ),
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Runs `<system>/bin/switch-to-configuration <action>`, as `nixos-rebuild` runs it.
async fn activate(system: &Path, action: &str) -> Result<()> {
    #[expect(
        clippy::disallowed_methods,
        reason = "the switch runs the system's own switch-to-configuration"
    )]
    let mut activate = Command::new(system.join("bin/switch-to-configuration"));
    activate.arg(action).env("NIXOS_INSTALL_BOOTLOADER", "0");
    run(&mut activate, ACTIVATE).await
}

/// Reloads the host process, which observes the host again, or starts it when it is stopped, and
/// waits for it to serve.
async fn reload() -> Result<()> {
    #[expect(
        clippy::disallowed_methods,
        reason = "the host binary alone speaks to systemd, and the switch reloads the host's unit"
    )]
    let mut reload = Command::new("systemctl");
    reload.args(["reload-or-restart", UNIT]);
    run(&mut reload, RESTART).await
}

/// Runs `command` to its exit within `deadline`, its output the unit's.
async fn run(command: &mut Command, deadline: Duration) -> Result<()> {
    let program = format!("{:?}", command.as_std());
    command.stdin(Stdio::null()).kill_on_drop(true);
    let status = tokio::time::timeout(deadline, command.status())
        .await
        .with_context(|| format!("{program} outlasted {deadline:?}"))?
        .with_context(|| format!("running {program}"))?;
    if !status.success() {
        bail!("{program} exited with {status}");
    }
    Ok(())
}
