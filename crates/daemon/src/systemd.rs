//! What binds the process to systemd and NixOS: [`Systemd`], a NixOS host's platform; the
//! credential and state directory systemd hands the unit, the journal as the process's
//! subscriber and its diagnostics ([`journal`]), `sd_notify`, NixOS's links, the switch's
//! transient unit ([`switch`]), and [`sshd`], the sshd a guest's vsock socket runs.

mod journal;
pub(crate) mod manager;
mod platform;
pub(crate) mod switch;

use std::convert::Infallible;
use std::env;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use identity::Credential;
use log::Log;
use nix::{Profile, System};
use protocol::Folds;
use tracing_subscriber::prelude::*;

pub(crate) use self::platform::Systemd;
use crate::serve::{self, SSH};
use crate::tasks::supervisor::{Restart, Supervisor, Task};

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
pub(crate) fn credential() -> Result<Credential> {
    let credentials =
        env::var_os("CREDENTIALS_DIRECTORY").context("`$CREDENTIALS_DIRECTORY` not set")?;
    Credential::read(Path::new(&credentials).join(Credential::NAME))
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
/// `diagnostic` topic, filtered as [`serve::filter`] says.
///
/// # Errors
///
/// The journal failing to connect.
pub(crate) fn subscriber() -> Result<()> {
    tracing_subscriber::registry()
        .with(tracing_journald::layer().context("failed to connect to the journal")?)
        .with(serve::filter())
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

/// Spawns into `tasks` the journal's forwarder of locket's units ([`journal::Journal`]), which
/// appends to `log` and keeps its cursor in `state`; and the check of what the host keeps
/// ([`Unkept`]).
fn tasks(tasks: &mut Supervisor, log: &Log, state: &Path) {
    let units = [UNIT, SWITCH_UNIT].into_iter().flat_map(journal::unit);
    tasks.spawn(journal::Journal::new(
        units,
        state.join("journal-cursor"),
        log,
    ));
    tasks.spawn(Unkept);
}

/// How long after the process starts it checks what the host keeps.
const UNKEPT: std::time::Duration = std::time::Duration::from_mins(15);

/// The check of what the host keeps: [`UNKEPT`] after the process starts, it warns of each entry
/// written to the root that the running system keeps no path of ([`switch::entries`]), which the
/// next boot loses; the journal's forwarder appends the warning as a `Diagnostic`. A system that
/// keeps no paths is not checked.
#[derive(Debug)]
struct Unkept;

impl Task for Unkept {
    const NAME: &'static str = "unkept";
    const RESTART: Restart = Restart::No;

    /// Checks once, then holds.
    async fn run(&mut self, _: &mut Folds) -> Result<()> {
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
                let listed: Vec<String> = (unkept.iter())
                    .map(|path| format!("`{}`", path.display()))
                    .collect();
                tracing::warn!(
                    "paths the system does not keep, which the next boot loses: {}",
                    listed.join(", ")
                );
            }
            Err(error) => {
                tracing::warn!(error = %format_args!("{error:#}"), "failed to check what the host keeps");
            }
        }
        std::future::pending().await
    }
}

/// Replaces this process with the sshd of the server the host's process writes below `ssh` in the
/// state directory ([`serve::serve`]), on this process's standard input and output, as a guest's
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
