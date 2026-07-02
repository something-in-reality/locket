//! palm — reads a cluster-data repo and acts on it. `lock` resolves and writes
//! the cluster lock; `deploy` authors the lock and converges every host toward
//! the declared cluster.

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
        /// Cluster-data repo.
        #[arg(long)]
        data: PathBuf,
        /// Path to the seed — the one credential a deploy holds.
        #[arg(long)]
        seed: PathBuf,
    },
    /// Resolve the cluster and write its lock, without deploying.
    Lock {
        /// Cluster-data repo.
        #[arg(long)]
        data: PathBuf,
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
            deploy::reconcile(&seed, cluster, &data, &flake)
        }
        Cmd::Lock { data, seed } => {
            let seed = Seed::load(&seed)?;
            deploy::lock(&seed, cluster, &data)
        }
    }
}
