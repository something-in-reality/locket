//! The host process on Linux, under systemd: the credential and state directory systemd hands
//! the unit, `/run`'s tmpfs, the journal as the subscriber and as the source of diagnostics,
//! `sd_notify`, NixOS's links, and the switch as a transient unit.

mod journal;
pub(crate) mod switch;

use std::convert::Infallible;
use std::env;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use identity::Credential;
use jiff::Timestamp;
use log::Log;
use protocol::Declarations;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::prelude::*;

/// The host process's unit, `services.belmont`'s.
const UNIT: &str = "belmont.service";

/// The transient unit a switch runs as.
const SWITCH_UNIT: &str = "belmont-switch.service";

/// The link to the system the host runs, which NixOS's activation writes.
const CURRENT_SYSTEM: &str = "/run/current-system";

/// The link to the system the host booted.
const BOOTED_SYSTEM: &str = "/run/booted-system";

/// The system profile, which names the boot loader's default.
const SYSTEM_PROFILE: &str = "/nix/var/nix/profiles/system";

/// The directory that holds each user's shpool socket: `services.belmont.sessions`.
pub(crate) const SESSIONS: &str = "/run/shpool";

/// What converge reads the host from and reaches systemd with: NixOS's links and systemd's
/// programs, by default.
#[derive(Debug, Clone)]
pub(crate) struct Paths {
    /// The link to the system the host runs.
    pub(crate) current: PathBuf,
    /// The link to the system the host booted.
    pub(crate) booted: PathBuf,
    /// The system profile.
    pub(crate) profile: PathBuf,
    /// The program that starts a transient unit.
    pub(crate) systemd_run: PathBuf,
    /// The program that answers whether a unit runs.
    pub(crate) systemctl: PathBuf,
}

impl Default for Paths {
    fn default() -> Self {
        Paths {
            current: CURRENT_SYSTEM.into(),
            booted: BOOTED_SYSTEM.into(),
            profile: SYSTEM_PROFILE.into(),
            systemd_run: "systemd-run".into(),
            systemctl: "systemctl".into(),
        }
    }
}

/// Returns the host's credential, from the directory systemd sets for a unit that loads the
/// `belmont` credential.
///
/// # Errors
///
/// `$CREDENTIALS_DIRECTORY` missing, and the credential failing to read.
pub(crate) fn credential() -> Result<Credential> {
    let credentials = env::var_os("CREDENTIALS_DIRECTORY").context(
        "expected $CREDENTIALS_DIRECTORY, which systemd sets for a unit that loads the `belmont` \
         credential, found none",
    )?;
    Credential::read(Path::new(&credentials).join(Credential::NAME))
        .context("reading the host's credential")
}

/// Returns the process's state directory, the unit's `StateDirectory=`.
///
/// # Errors
///
/// `$STATE_DIRECTORY` missing.
pub(crate) fn state() -> Result<PathBuf> {
    let state = env::var_os("STATE_DIRECTORY")
        .context("expected $STATE_DIRECTORY, which systemd sets for the unit, found none")?;
    Ok(PathBuf::from(state))
}

/// Creates `path` on `/run`, the tmpfs NixOS mounts, which holds it in memory.
///
/// # Errors
///
/// The directory failing to be created.
pub(crate) fn memory_directory(path: &Path) -> Result<()> {
    fs_err::create_dir_all(path)?;
    Ok(())
}

/// Sends the process's events through `filter` to the journal, under the process's unit.
///
/// # Errors
///
/// The journal failing to connect.
pub(crate) fn subscriber(filter: EnvFilter) -> Result<()> {
    tracing_subscriber::registry()
        .with(tracing_journald::layer().context("connecting to the journal")?)
        .with(filter)
        .init();
    Ok(())
}

/// Tells systemd the process is ready, which the unit's `Type=notify` waits for.
///
/// # Errors
///
/// The notification failing to send.
pub(crate) fn ready() -> Result<()> {
    sd_notify::notify(&[sd_notify::NotifyState::Ready]).context("notifying systemd")
}

/// Spawns into `tasks` the journal's forwarder of belmont's units ([`journal::Journal`]), which
/// appends to `log` and keeps its cursor in `state`, and returns the journal time of the newest
/// entry it has forwarded.
pub(crate) fn diagnostics(
    tasks: &mut JoinSet<Result<Infallible>>,
    log: &Log,
    state: &Path,
    declarations: &Declarations,
) -> watch::Receiver<Timestamp> {
    let units = [UNIT, SWITCH_UNIT].map(|unit| format!("--unit={unit}"));
    let (journal, forwarded) = journal::Journal::new(units, state.join("journal-cursor"), log);
    tasks.spawn(journal.run(declarations.clone()));
    forwarded
}
