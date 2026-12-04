//! What binds the daemon to systemd and NixOS: [`Systemd`], a NixOS host's platform; the
//! credential and state directory systemd hands the unit, the journal as the daemon's subscriber
//! and its diagnostics ([`journal`]), `sd_notify`, NixOS's links, the switch's transient unit
//! ([`switch`]) and its trial ([`trial`]), and [`sshd`], the sshd a guest's vsock socket runs.

mod journal;
pub(crate) mod manager;
mod platform;
pub(crate) mod switch;
pub(crate) mod trial;

use std::convert::Infallible;
use std::env;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};

use std::sync::Arc;

use anyhow::{Context as _, Result};
use control::Folds;
use identity::{Credential, Host};
use log::Log;
use nix::{Profile, System};
use tokio::sync::Mutex;
use tracing_subscriber::prelude::*;

pub(crate) use self::platform::Systemd;
use crate::platform::SSH;
use crate::supervisor::{Restart, Supervisor};

/// The journal's forwarder's cursor, in the state directory.
const JOURNAL_CURSOR: &str = "journal-cursor";

/// A switch's trial, in the state directory.
pub(crate) const TRIAL: &str = "trial";

/// Why the daemon has not confirmed the trial, in the state directory.
pub(crate) const UNCONFIRMED: &str = "unconfirmed";

/// The host process's unit, `services.locket`'s.
const UNIT: &str = "locket.service";

/// The transient unit a switch runs as.
const SWITCH_UNIT: &str = "locket-switch.service";

/// The transient unit the host process starts before it confirms a trial, as it starts a switch.
const CONFIRM_UNIT: &str = "locket-confirm.service";

/// What a NixOS host is read from: NixOS's links, by default.
#[derive(Debug, Clone)]
pub(crate) struct Paths {
    /// The link to the system the host runs.
    pub(crate) current: PathBuf,
    /// The link to the system the host booted.
    pub(crate) booted: PathBuf,
    /// The system profile.
    pub(crate) profile: PathBuf,
}

impl Default for Paths {
    fn default() -> Self {
        Paths {
            current: System::CURRENT.into(),
            booted: System::BOOTED.into(),
            profile: Profile::SYSTEM.into(),
        }
    }
}

/// Returns the host's credential, from the directory systemd sets for a unit that loads the
/// `locket` credential.
///
/// # Errors
///
/// `$CREDENTIALS_DIRECTORY` missing, and the credential failing to read.
pub(crate) fn credential() -> Result<Credential<Host>> {
    let credentials =
        env::var_os("CREDENTIALS_DIRECTORY").context("`$CREDENTIALS_DIRECTORY` not set")?;
    Credential::read(Path::new(&credentials).join(Credential::<Host>::NAME))
        .context("failed to read the host credential")
}

/// Returns the process's state directory, the unit's `StateDirectory=`.
///
/// # Errors
///
/// `$STATE_DIRECTORY` missing.
pub(crate) fn state() -> Result<PathBuf> {
    let state = env::var_os("STATE_DIRECTORY").context("`$STATE_DIRECTORY` not set")?;
    Ok(PathBuf::from(state))
}

/// Sends the process's events to the journal, under the process's unit, and from it to the
/// `diagnostic` topic, filtered as [`crate::filter`] says.
///
/// # Errors
///
/// The journal failing to connect.
pub(crate) fn subscriber() -> Result<()> {
    tracing_subscriber::registry()
        .with(tracing_journald::layer().context("failed to connect to the journal")?)
        .with(crate::filter())
        .init();
    Ok(())
}

/// Tells systemd the process is ready, which the unit's `Type=notify` waits for.
///
/// # Errors
///
/// The notification failing to send.
fn ready() -> Result<()> {
    sd_notify::notify(&[sd_notify::NotifyState::Ready]).context("failed to notify systemd")
}

/// Spawns into `tasks` the journal's forwarder of locket's units ([`journal::forward`]), which
/// appends to `log`, waits on `folds` while the log refuses, and keeps its cursor in `state`; and
/// the check of what the host keeps ([`unkept`]).
fn spawn(tasks: &mut Supervisor, log: &Log, folds: &Folds, state: &Path) {
    let units: Vec<_> = [UNIT, SWITCH_UNIT]
        .into_iter()
        .flat_map(journal::unit)
        .collect();
    let (cursor, writer) = (state.join(JOURNAL_CURSOR), log.writer());
    let folds = Arc::new(Mutex::new(folds.clone()));
    tasks.spawn("journal", Restart::Always, move || {
        let (units, cursor, writer) = (units.clone(), cursor.clone(), writer.clone());
        let folds = Arc::clone(&folds);
        async move {
            let mut folds = folds.lock().await;
            journal::forward(units, &cursor, &writer, &mut folds).await
        }
    });
    tasks.spawn("unkept", Restart::No, unkept);
}

/// How long after the daemon starts it checks what the host keeps.
const UNKEPT: std::time::Duration = std::time::Duration::from_mins(15);

/// The check of what the host keeps: [`UNKEPT`] after the daemon starts, it warns of each entry
/// written to the root that the running system keeps no path of ([`switch::entries`]), which the
/// next boot loses; the journal's forwarder appends the warning as a `Diagnostic`. A system that
/// keeps no paths is not checked. Checks once, then holds.
async fn unkept() -> Result<()> {
    tokio::time::sleep(UNKEPT).await;
    let unkept = switch::layout(Path::new(System::CURRENT)).and_then(|layout| {
        let Some(persistence) = layout.persistence else {
            return Ok(Vec::new());
        };
        Ok(persistence.unkept(switch::entries(Path::new("/"))?))
    });
    match unkept {
        Ok(unkept) if unkept.is_empty() => {}
        Ok(unkept) => {
            tracing::warn!(
                "paths the system does not keep, which the next boot loses: {}",
                switch::listed(&unkept)
            );
        }
        Err(error) => {
            tracing::warn!(error = %format_args!("{error:#}"), "failed to check what the host keeps");
        }
    }
    std::future::pending().await
}

/// Replaces this process with the sshd of the server the host's process writes below `ssh` in the
/// state directory ([`crate::serve()`]), on this process's standard input and output, as a guest's
/// vsock socket runs it. Returns only the reason sshd failed to start.
///
/// # Errors
///
/// `$STATE_DIRECTORY` missing, and sshd failing to start.
pub(crate) fn sshd() -> Result<Infallible> {
    let state = state()?;
    let error = ssh::Server::from(state.join(SSH)).sshd().exec();
    Err(error).context("failed to run sshd")
}
