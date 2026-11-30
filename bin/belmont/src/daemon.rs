//! `belmont daemon`: a NixOS host's one belmont process, under systemd.
//!
//! The daemon binds the host's one endpoint and serves its protocols on one router: admission,
//! whose `protocol::admission::Admission` is also the endpoint's hook; exec, OpenSSH's `sshd -i` on
//! each of its streams; and the log and the blob store on the hosts whose roles name them. It runs
//! its tasks in one set: the journal's forwarder and converge on every host, the task that keeps
//! the blob store's tags beside a blob store, and the builder on a builder. Each task decides from
//! the log's folds through `protocol`'s pure decisions. The process runs until systemd stops it or
//! a task fails, when it exits and systemd restarts it.
//!
//! The process reads its credential and state directory from what systemd hands the unit, logs to
//! the journal, tells systemd it is ready with `sd_notify`, and reads the host from NixOS's links.
//! The hidden subcommand `belmont switch` is the transient unit converge starts to switch the
//! host's system. The daemon reads no declaration: no module below this one imports `lock` or
//! `build`.

mod backoff;
mod blobs;
mod builder;
mod converge;
mod install;
mod journal;
mod secrets;
mod serve;
mod switch;
mod trial;

use std::convert::Infallible;
use std::env;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use clap::Subcommand;
use identity::Credential;
use jiff::Timestamp;
use log::Log;
use protocol::Declarations;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::prelude::*;

/// The events that reach the journal, and from it the `diagnostic` topic, unless `RUST_LOG` names
/// others: those at `info` and above, and of QUIC's state machine and iroh's router their errors
/// alone. The first warns of each path it gives up on, which every client that leaves without
/// closing its connection causes, and the second of each connection no protocol took, which any
/// endpoint that reaches the host's port causes. A protocol's handler logs what its own
/// connection did wrong.
const EVENTS: &str = "info,noq_proto=error,iroh::protocol=error";

/// What systemd runs on a NixOS host, and the switch the daemon starts.
#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// a NixOS host's process, which systemd runs
    #[command(override_usage = "belmont daemon --config <path> --secrets <path>")]
    Daemon {
        /// The process's configuration, as TOML
        #[arg(long, value_name = "path")]
        config: PathBuf,
        /// The link to the directory the host's secrets are opened into, which each secret's
        /// destination links through
        #[arg(long, value_name = "path")]
        secrets: PathBuf,
    },
    /// switch the host to a system, and back on failure
    #[command(hide = true)]
    Switch(switch::Switch),
}

impl Command {
    /// Runs the daemon or the switch, its events to the journal.
    ///
    /// # Errors
    ///
    /// The subscriber failing to start, and what the daemon or the switch returns.
    pub(crate) async fn run(self) -> Result<()> {
        let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| EVENTS.to_owned());
        subscriber(EnvFilter::new(filter))?;
        match self {
            Command::Daemon { config, secrets } => serve::serve(&config, &secrets).await,
            Command::Switch(switch) => switch.run().await,
        }
    }
}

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

/// What converge reads the host from: NixOS's links, by default.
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
            current: CURRENT_SYSTEM.into(),
            booted: BOOTED_SYSTEM.into(),
            profile: SYSTEM_PROFILE.into(),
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
