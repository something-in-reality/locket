//! [`Switch`]: `belmont-nixos switch <system>`, the switch converge starts as a transient systemd
//! unit, so it outlives the restart of the process the activation may cause.
//!
//! A switch tries, then commits, and each step it takes rests on a record it read. The state
//! directory holds the trial at [`TRIAL`], a `Status` of the system in one of three phases
//! ([`Phase`]). Converge starts the unit and records the trial as unconfirmed, which is the failure
//! a reboot during the trial leaves; the unit activates nothing until it reads that record. It
//! syncs every filesystem, so a reboot keeps the trial and the system's closure, and activates the
//! system with `switch-to-configuration test`, which leaves the system profile and the boot entries
//! alone and restarts `belmont.service` when the system changes its unit. It then reloads the unit,
//! or starts it when it is stopped, and waits a bound to read the trial as confirmed: the host
//! process, restarted or not, records the confirmation once a new fold of the log resolves while it
//! runs the system. A trial that is removed is a failed switch, as one that stays unconfirmed is.
//! Confirmed, the unit sets the system profile with `nix-env --set`, installs the boot entry with
//! `switch-to-configuration boot`, as `nixos-rebuild switch` does, and reloads the host process,
//! which then reports the system. Failed, unconfirmed, or confirmed and then failing to commit, it
//! activates the system that was running by its store path, records the failure in place of the
//! trial, with the failure of that activation when it fails too, and reloads `belmont.service`,
//! whose process appends the failure. A reboot during a trial boots the system profile, which still
//! names the system that was running, and that process appends the failure as well.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use identity::Format as _;
use nix::{StorePath, System};
use protocol::Status;
use tokio::process::Command;
use tracing::{info, warn};

use super::{CURRENT_SYSTEM, SYSTEM_PROFILE, UNIT};

/// The file in the state directory that records a trial: its phase, and then its failure.
pub(crate) const TRIAL: &str = "trial";

/// The failure an unconfirmed trial records: the one a reboot during the trial leaves.
const INCOMPLETE: &str = "the switch did not complete";

/// The longest converge takes to record the trial of the switch it started.
const RECORD: Duration = Duration::from_secs(10);

/// The longest setting the profile takes.
const PROFILE: Duration = Duration::from_mins(2);

/// The longest `switch-to-configuration` takes.
const ACTIVATE: Duration = Duration::from_mins(10);

/// The longest the reload or start of the host process takes.
const RESTART: Duration = Duration::from_secs(90);

/// How often the switch reads the trial for its next phase.
const POLL: Duration = Duration::from_millis(500);

/// The longest a confirmed switch takes to commit and reload the host process: the profile set and
/// set back, the boot entry, and the reload.
pub(crate) const COMMIT: Duration = PROFILE
    .saturating_mul(2)
    .saturating_add(ACTIVATE)
    .saturating_add(RESTART);

/// What a trial's `Status` records of its switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    /// The switch waits for the host process to confirm the system: [`unconfirmed`].
    Unconfirmed,
    /// The host process reached the log while it ran the system: [`confirmed`]. The switch
    /// commits on reading it.
    Confirmed,
    /// The switch failed, with the error the `Status` holds.
    Failed,
}

impl Phase {
    /// Returns the phase `trial` records.
    pub(crate) fn of(trial: &Status) -> Phase {
        match &trial.result {
            Ok(()) => Phase::Confirmed,
            Err(error) if error == INCOMPLETE => Phase::Unconfirmed,
            Err(_) => Phase::Failed,
        }
    }
}

/// Returns the trial of `system` before its confirmation: the failed `Status` a reboot during the
/// trial leaves.
pub(crate) fn unconfirmed(system: &System) -> Status {
    failed(system, INCOMPLETE)
}

/// Returns the trial of `system` once the host process confirmed it.
pub(crate) fn confirmed(system: &System) -> Status {
    Status::new(system.clone(), Ok(()))
}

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
    /// Tries the system once it reads the trial converge recorded for it, and commits it once it
    /// reads the trial as confirmed; when either fails, activates the system that was running,
    /// records the failure in `$STATE_DIRECTORY` and reloads the host process.
    ///
    /// # Errors
    ///
    /// The trial staying unrecorded, in which case nothing is activated; the switch failing or
    /// going unconfirmed, the commit failing, and `$STATE_DIRECTORY` missing.
    pub(crate) async fn run(self) -> Result<()> {
        let state = std::env::var_os("STATE_DIRECTORY")
            .map(PathBuf::from)
            .context("expected $STATE_DIRECTORY, the host process's, found none")?;
        let running = fs_err::read_link(&self.current)?;
        let system = System::from(self.system.clone());
        self.phase(&state, Phase::Unconfirmed, RECORD)
            .await
            .context("expected the trial converge records, found none: nothing was activated")?;
        info!(%system, running = %running.display(), "trying");
        run(&mut Command::new("sync"), PROFILE).await?;
        let tried = match self.try_system(&state).await {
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
        if let Err(back) = activate(&running, "test").await {
            error = error.context(format!(
                "switching back to {} failed: {back:#}",
                running.display()
            ));
        }
        let failure = failed(&system, &format!("{error:#}"));
        if let Err(unrecorded) = record(&state, &failure) {
            warn!(
                error = format!("{unrecorded:#}"),
                "recording the failed switch"
            );
        }
        if let Err(reload) = reload().await {
            warn!(error = format!("{reload:#}"), "reloading the host process");
        }
        Err(error)
    }

    /// Activates the system, reloads the host process, and waits to read the trial as confirmed.
    async fn try_system(&self, state: &Path) -> Result<()> {
        activate(&PathBuf::from(&self.system), "test").await?;
        reload().await.context("the host process did not serve")?;
        let bound = Duration::from_secs(self.confirm);
        self.phase(state, Phase::Confirmed, bound)
            .await
            .context("the system did not reach the log")
    }

    /// Returns once `state` records the trial of this system in `phase`. The wait for an
    /// unconfirmed trial outlasts whatever an earlier switch left, which converge replaces.
    ///
    /// # Errors
    ///
    /// The trial failing to read, the wait outlasting `bound`, and, in the wait for its
    /// confirmation, the trial removed or replaced by another.
    async fn phase(&self, state: &Path, phase: Phase, bound: Duration) -> Result<()> {
        let recorded = async {
            loop {
                let found = trial(state)?;
                let recorded = found
                    .as_ref()
                    .filter(|trial| *trial.system.store_path() == self.system)
                    .map(Phase::of);
                if recorded == Some(phase) {
                    return Ok(());
                }
                if phase != Phase::Unconfirmed && recorded != Some(Phase::Unconfirmed) {
                    bail!(
                        "expected the unconfirmed trial of {}, found {found:?}",
                        self.system
                    );
                }
                tokio::time::sleep(POLL).await;
            }
        };
        tokio::time::timeout(bound, recorded)
            .await
            .with_context(|| format!("the trial's record stayed as it was for {bound:?}"))?
    }

    /// Sets the profile to the system and installs its boot entry. When the boot entry fails to
    /// install, sets the profile back to the system it named.
    async fn commit(&self) -> Result<()> {
        let committed = fs_err::canonicalize(&self.profile)?;
        self.set_profile(&PathBuf::from(&self.system)).await?;
        let installed = activate(&PathBuf::from(&self.system), "boot").await;
        if installed.is_err() {
            self.set_profile(&committed).await?;
        }
        installed
    }

    /// Sets the profile to `system`.
    async fn set_profile(&self, system: &Path) -> Result<()> {
        let mut profile = Command::new("nix-env");
        profile
            .arg("--profile")
            .arg(&self.profile)
            .arg("--set")
            .arg(system);
        run(&mut profile, PROFILE).await
    }
}

/// Returns the failed `Status` of `system` with `error`.
fn failed(system: &System, error: &str) -> Status {
    Status::new(system.clone(), Err(error.to_owned()))
}

/// Writes `status` as the trial `state` records and syncs it, so a reboot keeps it.
///
/// # Errors
///
/// The file failing to write.
pub(crate) fn record(state: &Path, status: &Status) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(state)?;
    file.write_all(&status.encode())?;
    file.as_file().sync_all()?;
    file.persist(state.join(TRIAL))?;
    fs_err::File::open(state)?.sync_all()?;
    Ok(())
}

/// Runs `<system>/bin/switch-to-configuration <action>`, as `nixos-rebuild` runs it.
async fn activate(system: &Path, action: &str) -> Result<()> {
    let mut activate = Command::new(system.join("bin/switch-to-configuration"));
    activate.arg(action).env("NIXOS_INSTALL_BOOTLOADER", "0");
    run(&mut activate, ACTIVATE).await
}

/// Reloads the host process, which observes the host again, or starts it when it is stopped, and
/// waits for it to serve.
async fn reload() -> Result<()> {
    run(
        Command::new("systemctl").args(["reload-or-restart", UNIT]),
        RESTART,
    )
    .await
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

/// Returns the trial `state` records, if any.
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

/// Removes the trial `state` records: its system is committed, or its failure reached the log.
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

    // A trial records its phase in its `Status`: unconfirmed as the failure a reboot leaves,
    // confirmed as a success, and any other failure as the failed switch.
    #[test]
    fn trial_records_its_phase() {
        let path = format!("/nix/store/{}-new", "a".repeat(32));
        let system = System::from(path.parse::<StorePath>().expect("a store path"));
        assert_eq!(Phase::of(&unconfirmed(&system)), Phase::Unconfirmed);
        assert_eq!(Phase::of(&confirmed(&system)), Phase::Confirmed);
        assert_eq!(Phase::of(&failed(&system, "exit 1")), Phase::Failed);
    }
}
