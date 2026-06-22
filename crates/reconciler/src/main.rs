//! reconciler — the daemon that owns deploy. It converges the fleet toward
//! the declared world, pull-based: data is pinned to a git remote and the
//! loop reconciles whenever the remote advances. The same program is the
//! break-glass tool — `reconcile` runs one pass by hand, against a local
//! tree, when the fleet can't reconcile itself.
//!
//! One way to deploy, two invocations. Deploy stays native (it drives nix,
//! ssh, nixos-anywhere) until mesh-native deploy retires that residue.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use identity::Seed;

mod pull;
mod status;

#[derive(Parser)]
#[command(
    name = "reconciler",
    version,
    about = "reconciler — converges the 012 fleet toward the declared world"
)]
struct Cli {
    /// palm flake the build evaluates against (defaults to ~/palm).
    #[arg(long, global = true)]
    flake: Option<PathBuf>,

    /// Cluster name (defaults to the sole manifest in clusters/).
    #[arg(long, global = true)]
    cluster: Option<String>,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Reconcile once against a local data tree — the break-glass pass.
    Reconcile {
        /// Cluster-data repo (defaults to the repo enclosing the cwd).
        #[arg(long)]
        data: Option<PathBuf>,
    },
    /// Pull a data git remote and reconcile whenever it advances.
    Watch {
        /// Git URL of the cluster-data repo.
        #[arg(long)]
        remote: String,
        /// Branch tracked as the source of truth.
        #[arg(long, default_value = "main")]
        branch: String,
        /// Local checkout (defaults to ~/.cache/012/reconciler/data).
        #[arg(long)]
        work_dir: Option<PathBuf>,
        /// Seconds between remote polls.
        #[arg(long, default_value_t = 30)]
        interval: u64,
    },
    /// Observe the fleet: ask one member to fold the matrix, and print it.
    Status {
        /// Cluster-data repo (defaults to the repo enclosing the cwd).
        #[arg(long)]
        data: Option<PathBuf>,
    },
}

fn flake_path(flake: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(flake) = flake {
        return Ok(flake);
    }
    Ok(identity::home()?.join("palm"))
}

fn default_work_dir() -> Result<PathBuf> {
    Ok(identity::home()?.join(".cache/012/reconciler/data"))
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let flake = flake_path(cli.flake)?;
    let cluster = cli.cluster.as_deref();
    let seed = Seed::load()?;
    match cli.cmd {
        Cmd::Reconcile { data } => deploy::reconcile(&seed, cluster, data.as_deref(), &flake),
        Cmd::Watch {
            remote,
            branch,
            work_dir,
            interval,
        } => {
            let work_dir = match work_dir {
                Some(d) => d,
                None => default_work_dir()?,
            };
            watch(
                &seed, &remote, &branch, &work_dir, interval, cluster, &flake,
            )
        }
        Cmd::Status { data } => {
            let generated = world::worldgen::plan(cluster, data.as_deref())?;
            tokio::runtime::Runtime::new()
                .context("starting tokio")?
                .block_on(status::run(&seed, &generated.world))
        }
    }
}

/// The continuous loop: fetch the remote, and when it advances, reset the
/// checkout to the new tip and converge that revision. A revision the operator
/// has not yet authored is skipped; a failed pass is retried next tick —
/// nothing is marked converged until it is handled.
fn watch(
    seed: &Seed,
    remote: &str,
    branch: &str,
    work_dir: &Path,
    interval: u64,
    cluster: Option<&str>,
    flake: &Path,
) -> Result<()> {
    let source = pull::Source::ensure(remote, branch, work_dir)?;
    println!(
        "reconciler watching {remote} ({branch}) every {interval}s → {}",
        work_dir.display()
    );
    let period = Duration::from_secs(interval);
    let mut converged: Option<String> = None;
    loop {
        match source.fetch() {
            Ok(rev) if converged.as_deref() != Some(rev.as_str()) => {
                println!("data advanced to {}", short(&rev));
                if let Err(e) = source.checkout(&rev) {
                    eprintln!(
                        "checkout {} failed: {e:#} — retrying next tick",
                        short(&rev)
                    );
                } else {
                    // A skip (unauthored revision) and a successful converge
                    // both mark the rev handled; only an error retries.
                    match converge_revision(seed, cluster, source.dir(), flake) {
                        Ok(()) => converged = Some(rev),
                        Err(e) => eprintln!("reconcile failed: {e:#} — retrying next tick"),
                    }
                }
            }
            Ok(_) => {}
            Err(e) => eprintln!("fetch failed: {e:#} — retrying next tick"),
        }
        std::thread::sleep(period);
    }
}

/// Converge one pulled revision, but only when the operator has already
/// authored it. On a correctly authored tree a converge writes nothing to the
/// data repo, and the next fetch resets the checkout anyway — so a revision
/// that still needs minting, sealing, or a fresh host's bootstrap is reported
/// and skipped rather than authored into a tree that will be thrown away.
fn converge_revision(seed: &Seed, cluster: Option<&str>, data: &Path, flake: &Path) -> Result<()> {
    let generated = world::worldgen::plan(cluster, Some(data))?;
    if let Some(reason) = deploy::needs_authoring(&generated) {
        eprintln!("{reason} — run `reconciler reconcile` and push; skipping this revision");
        return Ok(());
    }
    deploy::reconcile(seed, cluster, Some(data), flake)
}

fn short(rev: &str) -> &str {
    &rev[..rev.len().min(12)]
}
