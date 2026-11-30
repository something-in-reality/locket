//! `belmont daemon`: a host's one belmont process, on Linux under systemd and on macOS under
//! launchd.
//!
//! The daemon binds the host's one endpoint and serves its protocols on one router: admission,
//! whose `protocol::admission::Admission` is also the endpoint's hook; exec; and the log and the
//! blob store on the hosts whose roles name them. It runs its tasks in one set: the platform's
//! diagnostics and converge on every host, the task that keeps the blob store's tags beside a
//! blob store, and the builder on a builder. Each task decides from the log's folds through
//! `protocol`'s pure decisions. The process runs until its service manager stops it or a task
//! fails, when it exits and the service manager restarts it.
//!
//! The hidden subcommand `belmont switch` is the process converge starts to switch the host's
//! system.
//!
//! The platform is a module selected by `cfg`, as `std`'s `sys` is: `linux` and `darwin`, each
//! imported as `platform`, each giving the modules both platforms share the same items: the
//! credential, the state directory, the directory in memory secrets open into, the subscriber,
//! readiness, diagnostics, the paths converge reads the host from, and the switch. The daemon
//! reads no declaration: no module below this one imports `lock` or `build`.

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
compile_error!("belmont runs on Linux and macOS, where a host's process runs");

mod backoff;
mod blobs;
mod builder;
mod converge;
#[cfg(target_os = "macos")]
mod darwin;
mod install;
#[cfg(target_os = "linux")]
mod linux;
mod secrets;
mod serve;
mod trial;

use std::path::PathBuf;

use anyhow::Result;
use clap::Subcommand;
use tracing_subscriber::EnvFilter;

#[cfg(target_os = "macos")]
use darwin as platform;
#[cfg(target_os = "linux")]
use linux as platform;

/// The events that reach the platform's log, and from the journal the `diagnostic` topic, unless
/// `RUST_LOG` names others: those at `info` and above, and of QUIC's state machine and iroh's
/// router their errors alone. The first warns of each path it gives up on, which every client
/// that leaves without closing its connection causes, and the second of each connection no
/// protocol took, which any endpoint that reaches the host's port causes. A protocol's handler
/// logs what its own connection did wrong.
const EVENTS: &str = "info,noq_proto=error,iroh::protocol=error";

/// What a host's service manager runs, and the switch the daemon starts.
#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// a host's process, which its service manager runs
    #[command(override_usage = "belmont daemon --config <path> --secrets <path> --sessions <path>")]
    Daemon {
        /// The process's configuration, as TOML
        #[arg(long, value_name = "path")]
        config: PathBuf,
        /// The link to the directory the host's secrets are opened into, which each secret's
        /// destination links through
        #[arg(long, value_name = "path")]
        secrets: PathBuf,
        /// The directory that holds each user's shpool socket: `services.belmont.sessions`
        #[arg(long, value_name = "path")]
        sessions: PathBuf,
    },
    /// switch the host to a system, and back on failure
    #[command(hide = true)]
    Switch(platform::switch::Switch),
}

impl Command {
    /// Runs the daemon or the switch, its events through the platform's log.
    ///
    /// # Errors
    ///
    /// The subscriber failing to start, and what the daemon or the switch returns.
    pub(crate) async fn run(self) -> Result<()> {
        let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| EVENTS.to_owned());
        platform::subscriber(EnvFilter::new(filter))?;
        match self {
            Command::Daemon {
                config,
                secrets,
                sessions,
            } => serve::serve(&config, &secrets, sessions).await,
            Command::Switch(switch) => switch.run().await,
        }
    }
}
