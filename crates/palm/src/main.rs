//! palm — the tool. Reads a cluster-data repo and acts on it: `deploy`
//! converges the cluster toward its declaration, and `new` scaffolds an app
//! from the template.
//!
//! `deploy` is the break-glass pass — one pass, no retries — run by hand
//! against a local data tree. It converges the host palm runs on directly;
//! remote hosts await the network transport that lands with the log.
//!
//! Observing the fleet and converging continuously from the log are deferred
//! (§5): both belong on the log, where palmd writes and an app reads, not as a
//! second operator channel beside deploy.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use identity::Seed;

#[derive(Parser)]
#[command(
    name = "palm",
    version,
    about = "palm — reads a cluster-data repo and deploys it"
)]
struct Cli {
    /// palm flake the build evaluates against (defaults to ~/palm).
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
    },
    /// Scaffold a new app from the palm template into a new directory.
    New {
        /// Directory to create the app in.
        dir: PathBuf,
    },
}

fn flake_path(flake: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(flake) = flake {
        return Ok(flake);
    }
    Ok(identity::home()?.join("palm"))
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
        Cmd::Lock { data } => deploy::lock(cluster, data.as_deref()),
        Cmd::New { dir } => new(&flake, &dir),
    }
}

/// Scaffold a new app from the palm `#app` template into a new directory (the
/// scaffolded app then imports `flakeModules.app` for its build). The app is
/// its logic plus a short declaration; everything else — deploying, running,
/// updating, testing — is provided by the template.
fn new(flake: &Path, dir: &Path) -> Result<()> {
    let template = format!("{}#app", flake.display());
    let status = Command::new("nix")
        .args(["flake", "new", "-t", &template])
        .arg(dir)
        .status()
        .context("running nix flake new")?;
    if !status.success() {
        bail!("nix flake new exited with {status}");
    }
    println!("scaffolded a new app → {}", dir.display());
    Ok(())
}
