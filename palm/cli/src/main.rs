//! palm — the tool. Reads a cluster-data repo and acts on it: `deploy`
//! converges the cluster toward its declaration.
//!
//! `deploy` is the break-glass pass — one pass, no retries — run by hand
//! against a local data tree. It converges the host palm runs on directly;
//! remote hosts await the network transport that lands with the log.
//!
//! Observing the fleet and converging continuously from the log are deferred
//! (§5): both belong on the log, where irohd writes and an app reads, not as a
//! second control channel beside deploy.

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use palm::deploy;
use palm::identity::{self, Seed};

#[derive(Parser)]
#[command(
    name = "palm",
    version,
    about = "palm — reads a cluster-data repo and deploys it"
)]
struct Cli {
    /// palm flake the build evaluates against (defaults to ~/belmont).
    #[arg(long, global = true)]
    flake: Option<PathBuf>,

    /// Cluster name (defaults to the sole cluster in clusters/).
    #[arg(long, global = true)]
    cluster: Option<String>,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Deploy a cluster: author the lock, then converge every host toward it.
    Deploy {
        /// Cluster-data repo (defaults to the repo enclosing the cwd).
        #[arg(long)]
        data: Option<PathBuf>,
        /// Path to the seed — the one credential a deploy holds.
        #[arg(long)]
        seed: PathBuf,
    },
    /// Resolve the cluster and write its lock, without deploying.
    Lock {
        /// Cluster-data repo (defaults to the repo enclosing the cwd).
        #[arg(long)]
        data: Option<PathBuf>,
        /// Path to the seed — the lock's identity facts are derived from it.
        #[arg(long)]
        seed: PathBuf,
    },
}

fn flake_path(flake: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(flake) = flake {
        return Ok(flake);
    }
    Ok(identity::home()?.join("belmont"))
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let flake = flake_path(cli.flake)?;
    let cluster = cli.cluster.as_deref();
    match cli.cmd {
        Cmd::Deploy { data, seed } => {
            let seed = Seed::load(&seed)?;
            deploy::reconcile(&seed, cluster, data.as_deref(), &flake)
        }
        Cmd::Lock { data, seed } => {
            let seed = Seed::load(&seed)?;
            deploy::lock(&seed, cluster, data.as_deref())
        }
    }
}
