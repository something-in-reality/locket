//! [`Switch`]: `belmont switch <system>`, which converge starts as a transient systemd unit
//! through [`Launcher`], so it outlives the restart of the process the activation may cause, and
//! asks systemd about.
//!
//! A switch tries, then commits, and each step it takes rests on a record it read: the
//! [`Trial`] in the state directory. Converge starts the unit and records
//! the trial as unconfirmed, which is what a reboot during the trial leaves, and the unit
//! activates nothing until it reads that record. It syncs every filesystem, so a reboot keeps the
//! trial and the system's closure, and activates the system with `switch-to-configuration test`,
//! which leaves the system profile and the boot entries alone and restarts `belmont.service` when
//! the system changes its unit. It then reloads the unit, or starts it when it is stopped, and
//! waits a bound to read the trial as confirmed: the host process, restarted or not, records the
//! confirmation once a new fold of the log resolves while it runs the system. A trial that is
//! removed or replaced meanwhile is a failed switch, as one that stays unconfirmed is. Confirmed,
//! the unit sets the system profile with `nix-env --set`, installs the boot entry with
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

use super::{CURRENT_SYSTEM, SWITCH_UNIT, SYSTEM_PROFILE, UNIT};
use crate::daemon::trial::{self, POLL, Phase, Trial};

/// The longest `systemd-run` takes to start the switch, and `systemctl` to answer whether it
/// runs.
const START: Duration = Duration::from_secs(30);

/// The longest setting the profile takes.
const PROFILE: Duration = Duration::from_mins(2);

/// The longest `switch-to-configuration` takes.
const ACTIVATE: Duration = Duration::from_mins(10);

/// The longest the reload or start of the host process takes.
const RESTART: Duration = Duration::from_secs(90);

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
        let system = &self.system;
        let trial = trial::unconfirmed(&state, &self.system)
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

/// The switch's transient unit, which converge starts and asks systemd about: the host process's
/// state directory, handed to the unit, and the programs that reach systemd.
#[derive(Debug, Clone)]
pub(crate) struct Launcher {
    /// The host process's state directory, which holds the trial.
    state: PathBuf,
    /// The program that starts a transient unit.
    systemd_run: PathBuf,
    /// The program that answers whether a unit runs.
    systemctl: PathBuf,
}

#[cfg(test)]
impl Launcher {
    /// Returns this launcher reaching systemd through `systemd_run` and `systemctl`.
    pub(crate) fn programs(self, systemd_run: PathBuf, systemctl: PathBuf) -> Self {
        Launcher {
            systemd_run,
            systemctl,
            ..self
        }
    }
}

impl Launcher {
    /// Returns the launcher of the switch whose trial the state directory `state` holds.
    pub(crate) fn new(state: PathBuf) -> Self {
        Launcher {
            state,
            systemd_run: "systemd-run".into(),
            systemctl: "systemctl".into(),
        }
    }

    /// Starts `belmont switch <system>` as the transient unit, as `nixos-rebuild` starts
    /// `switch-to-configuration`, with this unit's `PATH` and the state directory as its own.
    /// systemd holds one unit of the name, so a switch under way refuses the next.
    ///
    /// # Errors
    ///
    /// `systemd-run` failing, and outlasting [`START`].
    pub(crate) async fn start(&self, system: &System) -> Result<()> {
        let program = std::env::current_exe().context("locating this program")?;
        #[expect(
            clippy::disallowed_methods,
            reason = "the host binary alone speaks to systemd, and the switch is a transient unit"
        )]
        let mut command = Command::new(&self.systemd_run);
        command
            .arg(format!("--unit={SWITCH_UNIT}"))
            .args(["--collect", "--no-ask-password", "--quiet"])
            .arg("--service-type=exec")
            .args(["-E", "PATH", "-E", "LOCALE_ARCHIVE", "-E", "NIXOS_NO_CHECK"])
            .arg("-E")
            .arg(format!("STATE_DIRECTORY={}", self.state.display()))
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

    /// Returns whether the switch's transient unit runs, as `systemctl is-active` answers.
    ///
    /// # Errors
    ///
    /// `systemctl` failing to run, and outlasting [`START`].
    pub(crate) async fn running(&self) -> Result<bool> {
        #[expect(
            clippy::disallowed_methods,
            reason = "the host binary alone speaks to systemd, and asks it whether the switch runs"
        )]
        let mut command = Command::new(&self.systemctl);
        command
            .args(["is-active", "--quiet", SWITCH_UNIT])
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let status = tokio::time::timeout(START, command.status())
            .await
            .context("systemctl outlasted its bound")??;
        Ok(status.success())
    }
}

/// Returns once `trial`, as it was recorded unconfirmed, is recorded as confirmed.
///
/// # Errors
///
/// The trial failing to read, and the trial removed or replaced by another.
async fn confirmed(state: &Path, trial: &Trial) -> Result<()> {
    loop {
        match trial::recorded(state)? {
            Some(found) if found == *trial => {}
            Some(found) if found == trial.with(Phase::Confirmed) => return Ok(()),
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
