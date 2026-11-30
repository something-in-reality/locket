//! belmont-host: a host's one belmont process, on Linux under systemd and on macOS under launchd.
//!
//! `belmont-host serve` binds the host's one endpoint and serves its protocols on one router:
//! admission, whose `protocol::admission::Admission` is also the endpoint's hook; exec; and the
//! log and the blob store on the hosts whose roles name them. It runs its tasks in one set: the
//! platform's diagnostics and converge on every host, the task that keeps the blob store's tags
//! beside a blob store, and the builder on a builder. Each task decides from the log's folds
//! through `protocol`'s pure decisions. The process runs until its service manager stops it or a
//! task fails, when it exits and the service manager restarts it.
//!
//! The hidden subcommand is `switch`, the process converge starts to switch the host's system.
//!
//! The platform is a module selected by `cfg`, as `std`'s `sys` is: `linux` and `darwin`, each
//! imported as `platform`, each giving the modules both platforms share the same items: the
//! credential, the state directory, the directory in memory secrets open into, the subscriber,
//! readiness, diagnostics, the paths converge reads the host from, and the switch.

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
compile_error!("belmont-host runs on Linux and macOS, as a host's process");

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
use clap::{Parser, Subcommand};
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

/// The command line.
#[derive(Debug, Parser)]
#[command(version, about = "Runs a host's belmont process")]
struct Arguments {
    #[command(subcommand)]
    command: Command,
}

/// What the process runs.
#[derive(Debug, Subcommand)]
enum Command {
    /// Serves the host: its protocols on its endpoint, and its tasks.
    Serve {
        /// The process's configuration, as TOML.
        #[arg(long)]
        config: PathBuf,
        /// The link to the directory the host's secrets are opened into, which each secret's
        /// destination links through.
        #[arg(long)]
        secrets: PathBuf,
        /// The directory that holds each user's shpool socket.
        #[arg(long, default_value = platform::SESSIONS)]
        sessions: PathBuf,
    },
    /// Switches the host to `system`, and switches back on failure.
    #[command(hide = true)]
    Switch(platform::switch::Switch),
}

#[tokio::main]
async fn main() -> Result<()> {
    let arguments = Arguments::parse();
    let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| EVENTS.to_owned());
    platform::subscriber(EnvFilter::new(filter))?;
    match arguments.command {
        Command::Serve {
            config,
            secrets,
            sessions,
        } => serve::serve(&config, &secrets, sessions).await,
        Command::Switch(switch) => switch.run().await,
    }
}
