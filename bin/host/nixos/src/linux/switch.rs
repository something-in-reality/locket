//! [`Switch`]: `belmont-nixos switch <system>`, the switch converge starts as a transient systemd
//! unit, so it outlives the restart of the process the activation may cause.
//!
//! A switch tries, then commits. It records the trial in the state directory, as a failed `Status`
//! of the system, and syncs every filesystem, so a reboot keeps the trial and the system's closure.
//! It activates the system with `switch-to-configuration test`, which leaves the system profile and
//! the boot entries alone and restarts `belmont.service` when the system changes its unit. It then
//! reloads the unit, or starts it when it is stopped, and waits a bound for the trial's record to
//! be removed: the host process, restarted or not, removes it once a new fold of the log resolves
//! while it runs the system, which is the confirmation. Confirmed, it sets the system profile with
//! `nix-env --set` and installs the boot entry with `switch-to-configuration boot`, as
//! `nixos-rebuild switch` does. Failed, unconfirmed, or confirmed and then failing to commit, it
//! records the failure in place of the trial, activates the system that was running by its store
//! path, and reloads `belmont.service`, whose process appends the failure. A reboot during a
//! trial boots the system profile, which still names the system that was running, and that
//! process appends the failure as well.
//!
//! The failure is recorded once, before the way back, whose activation may start the process
//! that reads it: one try yields one failed `Status`. A way back that fails too is logged, and
//! reaches the log as the unit's diagnostics. A failure that cannot be recorded, as on a full
//! disk, joins the switch's error while the way back runs all the same.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use identity::Format as _;
use nix::{Profile, StorePath, System};
use protocol::Status;
use tokio::process::Command;
use tracing::{info, warn};

use super::{CURRENT_SYSTEM, SYSTEM_PROFILE, UNIT};

/// The file in the state directory that records a trial, and then its failure.
pub(crate) const TRIAL: &str = "trial";

/// The failure a trial records before it activates: the one a reboot during the trial leaves.
const INCOMPLETE: &str = "the switch did not complete";

/// The longest setting the profile takes.
const PROFILE: Duration = Duration::from_mins(2);

/// The longest `switch-to-configuration` takes.
const ACTIVATE: Duration = Duration::from_mins(10);

/// The longest the reload or start of the host process takes.
const RESTART: Duration = Duration::from_secs(90);

/// How often the switch looks for the confirmation.
const POLL: Duration = Duration::from_millis(500);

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
    /// Tries the system, and commits it once confirmed; when either fails, records the failure
    /// in `$STATE_DIRECTORY`, activates the system that was running and reloads the host process.
    ///
    /// # Errors
    ///
    /// The switch failing or going unconfirmed, the commit failing, and `$STATE_DIRECTORY`
    /// missing.
    pub(crate) async fn run(self) -> Result<()> {
        let state = std::env::var_os("STATE_DIRECTORY")
            .map(PathBuf::from)
            .context("expected $STATE_DIRECTORY, the host process's, found none")?;
        let trial = state.join(TRIAL);
        let running = fs_err::read_link(&self.current)?;
        let system = System::from(self.system.clone());
        info!(%system, running = %running.display(), "trying");
        record(&trial, &failed(&system, INCOMPLETE))?;
        #[expect(
            clippy::disallowed_methods,
            reason = "the switch syncs every filesystem with sync"
        )]
        let mut sync = Command::new("sync");
        run(&mut sync, PROFILE).await?;
        let tried = match self.try_system(&trial).await {
            Ok(()) => {
                info!(%system, "confirmed");
                self.commit()
                    .await
                    .context("committing the confirmed system")
            }
            Err(error) => Err(error),
        };
        let Err(mut error) = tried else {
            return Ok(());
        };
        warn!(%system, error = format!("{error:#}"), "switching back");
        if let Err(unrecorded) = record(&trial, &failed(&system, &format!("{error:#}"))) {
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

    /// Activates the system, reloads the host process, and waits for the trial's record to be
    /// removed.
    async fn try_system(&self, trial: &Path) -> Result<()> {
        activate(&PathBuf::from(&self.system), "test").await?;
        reload().await.context("the host process did not serve")?;
        let confirmed = async {
            while trial.try_exists()? {
                tokio::time::sleep(POLL).await;
            }
            Ok::<(), anyhow::Error>(())
        };
        let bound = Duration::from_secs(self.confirm);
        tokio::time::timeout(bound, confirmed)
            .await
            .with_context(|| format!("the system did not reach the log within {bound:?}"))?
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

/// Returns the failed `Status` of `system` with `error`.
fn failed(system: &System, error: &str) -> Status {
    Status::new(system.clone(), Err(error.to_owned()))
}

/// Returns whether `trial` awaits its confirmation on a host that runs `running`: it is a trial of
/// that system and records no failure of its own. Any other trial is a failed switch.
pub(crate) fn awaits_confirmation(trial: &Status, running: &System) -> bool {
    trial.system == *running
        && trial
            .result
            .as_ref()
            .is_err_and(|error| error == INCOMPLETE)
}

/// Writes `status` to `path` and syncs it, so a reboot keeps it.
fn record(path: &Path, status: &Status) -> Result<()> {
    let directory = path.parent().context("a state directory")?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(&status.encode())?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    fs_err::File::open(directory)?.sync_all()?;
    Ok(())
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

/// Returns the trial `state` records, or its failure, if any.
///
/// # Errors
///
/// The file failing to read or decode.
pub(crate) fn trial(state: &Path) -> Result<Option<Status>> {
    match fs_err::read(state.join(TRIAL)) {
        Ok(bytes) => Ok(Some(Status::decode(&bytes)?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Removes the trial `state` records: its system reached the log, or its failure did.
///
/// # Errors
///
/// The file failing to be removed.
pub(crate) fn remove(state: &Path) -> Result<()> {
    match fs_err::remove_file(state.join(TRIAL)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A trial awaits confirmation only while the host runs its system and it records the
    // switch as incomplete; a recorded failure of the running system is a failed switch.
    #[test]
    fn trial_with_a_failure_of_its_own_is_a_failed_switch() {
        let system = |name: &str| {
            let path = format!("/nix/store/{}-{name}", "a".repeat(32));
            System::from(path.parse::<StorePath>().expect("a store path"))
        };
        let (new, old) = (system("new"), system("old"));
        assert!(awaits_confirmation(&failed(&new, INCOMPLETE), &new));
        assert!(!awaits_confirmation(&failed(&new, INCOMPLETE), &old));
        assert!(!awaits_confirmation(&failed(&new, "exit 1"), &new));
    }
}
