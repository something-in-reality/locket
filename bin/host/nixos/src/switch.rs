//! [`Switch`]: `belmont-nixos switch <system>`, the switch converge starts as a transient systemd
//! unit, so it outlives the restart of the process it causes.
//!
//! It takes the steps `nixos-rebuild switch --store-path` takes for a built system: it sets the
//! system profile with `nix-env --set`, and runs the system's `switch-to-configuration switch`.
//! It then restarts `belmont.service` and waits a bound for the restart to complete: the unit is
//! of `Type=notify`, so the restart completes once the new process serves, which is its
//! confirmation. A switch that fails or goes unconfirmed leaves its failure as a `Status` in the
//! state directory, switches back to the generation before with `nix-env --rollback`, and
//! restarts `belmont.service`, whose new process appends that `Status`.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use identity::Format as _;
use nix::{StorePath, System};
use protocol::Status;
use tokio::process::Command;
use tracing::{info, warn};

/// The file in the state directory a failed switch leaves its `Status` in.
pub(crate) const FAILURE: &str = "switch-failure";

/// The longest setting the profile takes.
const PROFILE: Duration = Duration::from_mins(2);

/// The longest `switch-to-configuration` takes.
const ACTIVATE: Duration = Duration::from_mins(10);

/// The longest the new process takes to confirm.
const CONFIRM: Duration = Duration::from_secs(90);

/// The host process's unit.
const UNIT: &str = "belmont.service";

/// The switch to one system.
#[derive(Debug, clap::Args)]
pub(crate) struct Switch {
    /// The toplevel of the system to switch to.
    system: StorePath,
    /// The system profile.
    #[arg(long, default_value = "/nix/var/nix/profiles/system")]
    profile: PathBuf,
}

impl Switch {
    /// Switches to the system, and on a failed or unconfirmed switch leaves the failure in
    /// `$STATE_DIRECTORY`, switches back to the generation before, and restarts the host process.
    ///
    /// # Errors
    ///
    /// The switch failing or going unconfirmed, and `$STATE_DIRECTORY` missing.
    pub(crate) async fn run(self) -> Result<()> {
        let state = std::env::var_os("STATE_DIRECTORY")
            .map(PathBuf::from)
            .context("expected $STATE_DIRECTORY, which the transient unit sets, found none")?;
        let failure = state.join(FAILURE);
        remove(&failure)?;
        info!(system = %self.system, "switching");
        let Err(error) = self.switch().await else {
            info!(system = %self.system, "switched");
            return Ok(());
        };
        warn!(system = %self.system, error = format!("{error:#}"), "switching back");
        let status = Status {
            system: System::from(self.system.clone()),
            result: Err(format!("{error:#}")),
        };
        fs_err::write(&failure, status.encode())?;
        if let Err(rollback) = self.rollback().await {
            warn!(error = format!("{rollback:#}"), "switching back");
        }
        if let Err(restart) = run(Command::new("systemctl").args(["restart", UNIT]), CONFIRM).await
        {
            warn!(
                error = format!("{restart:#}"),
                "restarting the host process"
            );
        }
        Err(error)
    }

    /// Sets the profile to the system, activates it, and restarts the host process, which
    /// confirms once it serves.
    async fn switch(&self) -> Result<()> {
        let mut profile = Command::new("nix-env");
        profile
            .arg("--profile")
            .arg(&self.profile)
            .arg("--set")
            .arg(PathBuf::from(&self.system));
        run(&mut profile, PROFILE).await?;
        activate(&PathBuf::from(&self.system)).await?;
        run(Command::new("systemctl").args(["restart", UNIT]), CONFIRM)
            .await
            .context("the new process did not confirm")
    }

    /// Sets the profile to the generation before, and activates it.
    async fn rollback(&self) -> Result<()> {
        let mut profile = Command::new("nix-env");
        profile
            .arg("--profile")
            .arg(&self.profile)
            .arg("--rollback");
        run(&mut profile, PROFILE).await?;
        activate(&self.profile).await
    }
}

/// Runs `<system>/bin/switch-to-configuration switch`, as `nixos-rebuild` runs it.
async fn activate(system: &Path) -> Result<()> {
    let mut activate = Command::new(system.join("bin/switch-to-configuration"));
    activate.arg("switch").env("NIXOS_INSTALL_BOOTLOADER", "0");
    run(&mut activate, ACTIVATE).await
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

/// Removes the file at `path`, if any.
fn remove(path: &Path) -> Result<()> {
    match fs_err::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// Returns the `Status` a failed switch left in `state`, if any.
///
/// # Errors
///
/// The file failing to read or decode.
pub(crate) fn failure(state: &Path) -> Result<Option<Status>> {
    match fs_err::read(state.join(FAILURE)) {
        Ok(bytes) => Ok(Some(Status::decode(&bytes)?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Removes the `Status` a failed switch left in `state`, once the log holds it.
///
/// # Errors
///
/// The file failing to be removed.
pub(crate) fn reported(state: &Path) -> Result<()> {
    remove(&state.join(FAILURE))
}
