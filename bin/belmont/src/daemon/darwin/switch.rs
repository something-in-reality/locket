//! [`Switch`]: `belmont switch <system>` on macOS, in `darwin-rebuild switch`'s order: `nix-env
//! --set` on the system profile, then the system's `activate`. macOS has no trial activation and
//! no boot check.
//!
//! The switch acts on the [`Trial`](crate::daemon::trial::Trial) converge records, as on Linux,
//! and activates nothing until it reads it. A switch that succeeds removes the trial, and the host
//! process reads the system it left. A switch that fails records the failure in place of the
//! trial, sets the profile to the system it named before and activates that system, and returns
//! its failure; the host process appends the failed `Status`. Either way it then reloads the host
//! process, which observes the host again: `launchctl kill SIGHUP`, or `launchctl kickstart` when
//! the process is stopped.
//!
//! Converge starts the switch through [`Launcher`] as a process of its own process group: an
//! activation that changes the host process's daemon unloads it, and launchd ends the processes
//! of the daemon's group alone. The switch holds a lock on a file in the state directory while it
//! runs, which the launcher tries, as `systemctl is-active` answers for the transient unit on
//! Linux.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use nix::{Profile, StorePath, System};
use tokio::process::Command;
use tracing::{info, warn};

use super::{SERVICE, STATE, SYSTEM_PROFILE};
use crate::daemon::converge::{self, Switch as _};
use crate::daemon::trial::{self, POLL, Phase};

/// The file in the state directory a switch holds locked while it runs.
const LOCK: &str = "switch.lock";

/// The longest setting the profile takes.
const PROFILE: Duration = Duration::from_mins(2);

/// The longest the system's `activate` takes.
const ACTIVATE: Duration = Duration::from_mins(10);

/// The longest the switch takes to hold its lock once started.
const START: Duration = Duration::from_secs(30);

/// The longest `launchctl` takes.
const LAUNCHCTL: Duration = Duration::from_secs(30);

/// The switch to one system.
#[derive(Debug, clap::Args)]
pub(crate) struct Switch {
    /// The toplevel of the system to switch to.
    system: StorePath,
    /// The system profile.
    #[arg(long, default_value = SYSTEM_PROFILE)]
    profile: PathBuf,
    /// The state directory, which holds the switch's lock and its trial.
    #[arg(long, default_value = STATE)]
    state: PathBuf,
    /// The launchd service of the host process.
    #[arg(long, default_value = SERVICE)]
    service: String,
}

impl Switch {
    /// Once it reads the trial converge recorded for the system, sets the profile to the system,
    /// activates it, and removes the trial; when either fails, records the failure in place of
    /// the trial, sets the profile to the system it named before and activates that system. Then
    /// reloads the host process.
    ///
    /// # Errors
    ///
    /// Another switch running or the trial staying unrecorded, in which case nothing is
    /// activated; the profile failing to read; the switch failing, with the failure to record it
    /// and the way back's failure beside it; and the trial's removal or the reload after a
    /// successful switch failing.
    pub(crate) async fn run(self) -> Result<()> {
        let _lock = lock(&self.state)?;
        let previous = fs_err::canonicalize(&self.profile)?;
        let previous: StorePath = previous
            .to_str()
            .with_context(|| format!("the profile names {}", previous.display()))?
            .parse()?;
        let system = &self.system;
        let trial = trial::unconfirmed(&self.state, system)
            .await
            .context("expected the trial converge records, found none: nothing was activated")?;
        info!(%system, %previous, "switching");
        let Err(mut error) = self.switch_to(system).await else {
            trial::remove(&self.state)?;
            return reload(&self.service)
                .await
                .context("reloading the host process");
        };
        warn!(%system, error = format!("{error:#}"), "switching back");
        let failed = trial.with(Phase::Failed(format!("{error:#}")));
        if let Err(unrecorded) = trial::record(&self.state, &failed) {
            error = error.context(format!("recording the failure failed: {unrecorded:#}"));
        }
        if let Err(back) = self.switch_to(&previous).await {
            warn!(%previous, error = format!("{back:#}"), "switching back failed");
            error = error.context(format!("switching back to {previous} failed: {back:#}"));
        }
        if let Err(reload) = reload(&self.service).await {
            warn!(error = format!("{reload:#}"), "reloading the host process");
        }
        Err(error)
    }

    /// Sets the profile to `system`, then activates it, as `darwin-rebuild switch` does.
    async fn switch_to(&self, system: &StorePath) -> Result<()> {
        set_profile(&self.profile, system).await?;
        activate(&PathBuf::from(system)).await
    }
}

/// The switch's process group, which converge starts and asks about through the lock it holds in
/// the state directory.
#[derive(Debug, Clone)]
pub(crate) struct Launcher {
    /// The host process's state directory, which holds the switch's lock and its trial.
    state: PathBuf,
}

impl converge::Switch for Launcher {
    fn new(state: PathBuf) -> Self {
        Launcher { state }
    }

    /// Starts `belmont switch <system>` as a process of its own process group, holding its lock
    /// and trial in the state directory, with this process's environment and its output this
    /// process's, and returns once the switch holds its lock, as `systemd-run` returns once its
    /// unit is started, leaving it running. Called within the runtime, which reaps the process
    /// once it exits.
    ///
    /// # Errors
    ///
    /// The program failing to start, exiting before it holds the lock, as when another switch
    /// holds it, and holding none within [`START`].
    async fn start(&self, system: &System) -> Result<()> {
        let program = std::env::current_exe().context("locating this program")?;
        #[expect(
            clippy::disallowed_methods,
            reason = "the host process starts its own switch"
        )]
        let mut command = Command::new(program);
        command
            .arg("switch")
            .arg(PathBuf::from(system.store_path()))
            .arg("--state")
            .arg(&self.state)
            .stdin(Stdio::null())
            .process_group(0);
        info!(%system, "starting the switch");
        let mut child = command.spawn().context("starting the switch")?;
        let started = async {
            loop {
                if self.running().await? {
                    return Ok::<(), anyhow::Error>(());
                }
                if let Some(status) = child.try_wait()? {
                    bail!("the switch to {system} exited with {status} before it held its lock");
                }
                tokio::time::sleep(POLL).await;
            }
        };
        tokio::time::timeout(START, started)
            .await
            .with_context(|| format!("the switch to {system} held no lock within {START:?}"))?
    }

    /// Returns whether a switch runs: whether another process holds the lock in the state
    /// directory.
    ///
    /// # Errors
    ///
    /// The lock's file failing to open or to lock.
    async fn running(&self) -> Result<bool> {
        let file = open(&self.state)?;
        match file.try_lock() {
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(error)) => {
                Err(error).with_context(|| format!("locking {}", self.state.join(LOCK).display()))
            }
        }
    }
}

/// Returns the lock's file in `state`, locked, which the switch holds while it runs.
///
/// # Errors
///
/// The file failing to open, and another process holding the lock.
fn lock(state: &Path) -> Result<File> {
    let file = open(state)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => bail!("another switch runs: nothing was activated"),
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("locking {}", state.join(LOCK).display()))
        }
    }
}

/// Opens the lock's file in `state`, created when it is missing.
fn open(state: &Path) -> Result<File> {
    let path = state.join(LOCK);
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))
}

/// Sets `profile` to `system` ([`Profile::set`]), within [`PROFILE`].
async fn set_profile(profile: &Path, system: &StorePath) -> Result<()> {
    let profile = Profile::new(profile);
    tokio::time::timeout(PROFILE, profile.set(system))
        .await
        .with_context(|| format!("setting the profile to {system} outlasted {PROFILE:?}"))?
        .with_context(|| format!("setting the profile to {system}"))
}

/// Runs `<system>/activate`, as `darwin-rebuild switch` runs it.
async fn activate(system: &Path) -> Result<()> {
    #[expect(
        clippy::disallowed_methods,
        reason = "the switch runs the system's own activate"
    )]
    let mut activate = Command::new(system.join("activate"));
    run(&mut activate, ACTIVATE).await
}

/// Reloads the host process with SIGHUP, or starts it when it is stopped.
async fn reload(service: &str) -> Result<()> {
    #[expect(
        clippy::disallowed_methods,
        reason = "the host binary alone speaks to launchd, and the switch signals the host process"
    )]
    let mut signal = Command::new("launchctl");
    signal.args(["kill", "SIGHUP", service]);
    let Err(signalled) = run(&mut signal, LAUNCHCTL).await else {
        return Ok(());
    };
    info!(
        error = format!("{signalled:#}"),
        "starting the host process"
    );
    #[expect(
        clippy::disallowed_methods,
        reason = "the host binary alone speaks to launchd, and the switch starts the host process"
    )]
    let mut start = Command::new("launchctl");
    start.args(["kickstart", service]);
    run(&mut start, LAUNCHCTL).await
}

/// Runs `command` to its exit within `deadline`, its output the switch's.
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

#[cfg(test)]
mod tests {
    use super::*;

    // The lock in the state directory says whether a switch runs: held by the switch, it refuses
    // a second, and released, it is free.
    #[tokio::test]
    async fn lock_says_whether_a_switch_runs() {
        let state = tempfile::tempdir().expect("a directory");
        let launcher = <Launcher as converge::Switch>::new(state.path().to_owned());
        let running = async || {
            converge::Switch::running(&launcher)
                .await
                .expect("the lock")
        };
        assert!(!running().await);
        let held = lock(state.path()).expect("the lock");
        assert!(running().await);
        let refused = lock(state.path()).expect_err("a second switch");
        assert!(
            format!("{refused:#}").contains("another switch runs"),
            "{refused:#}"
        );
        drop(held);
        assert!(!running().await);
    }
}
