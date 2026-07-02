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

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Deploy a cluster: author the lock, then converge every host toward it.
    Deploy {
        /// The cluster directory (`<repo>/clusters/<name>`); the data repo
        /// derives from it.
        #[arg(long)]
        cluster: PathBuf,
        /// Path to the seed — the one credential a deploy holds.
        #[arg(long)]
        seed: PathBuf,
    },
    /// Resolve the cluster and write its lock, without deploying.
    Lock {
        /// The cluster directory (`<repo>/clusters/<name>`); the data repo
        /// derives from it.
        #[arg(long)]
        cluster: PathBuf,
        /// Path to the seed — the lock's identity facts are derived from it.
        #[arg(long)]
        seed: PathBuf,
    },
    /// Build host closures without touching any machine.
    Build {
        /// The cluster directory (`<repo>/clusters/<name>`); the data repo
        /// derives from it.
        #[arg(long)]
        cluster: PathBuf,
        /// Path to the seed — the lock's identity facts are derived from it.
        #[arg(long)]
        seed: PathBuf,
        /// Build only this host.
        #[arg(long)]
        host: Option<String>,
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
    match cli.cmd {
        Cmd::Deploy { cluster, seed } => {
            let seed = Seed::load(&seed)?;
            deploy::reconcile(&seed, &cluster, &flake)
        }
        Cmd::Lock { cluster, seed } => {
            let seed = Seed::load(&seed)?;
            deploy::lock(&seed, &cluster)
        }
        Cmd::Build {
            cluster,
            seed,
            host,
        } => {
            let seed = Seed::load(&seed)?;
            deploy::build(&seed, &cluster, &flake, host.as_deref())
        }
    }
}
