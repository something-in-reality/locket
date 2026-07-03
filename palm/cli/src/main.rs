//! palm — reads a cluster-data repo and acts on it. `check` validates it
//! without a seed; `lock` resolves and writes the cluster lock; `deploy`
//! authors the lock and converges every host toward the declared cluster;
//! `enroll` births a host from the installer image; `push` validates and
//! pushes the repo; `secret` seals plaintext into a `.secret` file.

use std::io::{IsTerminal, Read};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use palm::identity::Seed;
use palm::{deploy, enroll, push, resolve, secret};

#[derive(Parser)]
#[command(
    name = "palm",
    version,
    about = "palm — reads a cluster-data repo and deploys it"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Validate a cluster without a seed: manifest, feature dirs, and that the
    /// committed lock's host set still matches. What a git hook runs.
    Check {
        /// The cluster directory (`<repo>/clusters/<name>`); the data repo
        /// derives from it.
        #[arg(long)]
        cluster: PathBuf,
    },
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
    /// Enroll a newborn host booted from the installer image: build its
    /// closure, derive its identity, send both over the enrollment stream.
    Enroll {
        /// The cluster directory (`<repo>/clusters/<name>`); the data repo
        /// derives from it.
        #[arg(long)]
        cluster: PathBuf,
        /// Path to the seed — identity is derived, never carried.
        #[arg(long)]
        seed: PathBuf,
        /// The host to enroll, as the manifest declares it.
        #[arg(long)]
        host: String,
        /// The newborn's ephemeral endpoint id, read off its console.
        #[arg(long)]
        endpoint: String,
    },
    /// Validate every cluster and push the repo with its sealed credential.
    Push {
        /// The cluster directory (`<repo>/clusters/<name>`); the data repo
        /// derives from it.
        #[arg(long)]
        cluster: PathBuf,
        /// Path to the seed — the push credential is sealed to it.
        #[arg(long)]
        seed: PathBuf,
    },
    /// Seal a secret into a `.secret` file a feature tree can carry.
    Secret {
        /// Destination `.secret` file (inside a feature's home/ or root/ tree).
        #[arg(long)]
        path: PathBuf,
        /// The plaintext; read from stdin when omitted — that keeps it out of
        /// shell history and process listings.
        #[arg(long)]
        secret: Option<String>,
        /// Path to the seed — the sealing recipient derives from it.
        #[arg(long)]
        seed: PathBuf,
    },
}

fn main() -> Result<()> {
    // stdout is the product report; diagnostics ride stderr, quiet by default.
    let filter = tracing_subscriber::EnvFilter::builder()
        .with_default_directive(tracing::level_filters::LevelFilter::WARN.into())
        .from_env_lossy();
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .without_time()
        .init();

    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Check { cluster } => resolve::check(&cluster),
        Cmd::Deploy { cluster, seed } => {
            let seed = Seed::load(&seed)?;
            deploy::reconcile(&seed, &cluster)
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
            deploy::build(&seed, &cluster, host.as_deref())
        }
        Cmd::Enroll {
            cluster,
            seed,
            host,
            endpoint,
        } => {
            let seed = Seed::load(&seed)?;
            enroll::run(&seed, &cluster, &host, &endpoint)
        }
        Cmd::Push { cluster, seed } => {
            let seed = Seed::load(&seed)?;
            push::run(&seed, &cluster)
        }
        Cmd::Secret { path, secret, seed } => {
            let seed = Seed::load(&seed)?;
            if path.extension().is_none_or(|x| x != "secret") {
                bail!(
                    "{} does not end in .secret — only that name is sealed at \
                     rest and delivered at deploy",
                    path.display()
                );
            }
            let plain = match secret {
                Some(s) => zeroize::Zeroizing::new(s.into_bytes()),
                None => {
                    let mut buf = zeroize::Zeroizing::new(Vec::new());
                    std::io::stdin()
                        .read_to_end(&mut buf)
                        .context("reading plaintext from stdin")?;
                    buf
                }
            };
            let sealed = secret::seal(&seed, &plain)?;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
            std::fs::write(&path, sealed).with_context(|| format!("writing {}", path.display()))?;
            println!("sealed → {}", path.display());
            Ok(())
        }
    }
}
