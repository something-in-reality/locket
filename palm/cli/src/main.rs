//! palm — reads a cluster-data repo and acts on it. `check` validates it
//! without a seed; `lock` resolves and writes the cluster lock; `deploy`
//! converges every host toward remote main; `build` builds closures without
//! touching a machine; `enroll` provisions a host from the installer image;
//! `ssh` bridges to a host's sshd over the mesh; `rotate` reseals and
//! re-locks the repo under a new seed; `push` validates and pushes the repo;
//! `secret` seals plaintext into a `.secret` file.

use std::io::{IsTerminal, Read};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use palm::identity::Seed;
use palm::{deploy, enroll, push, resolve, rotate, secret, ssh};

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
    /// Deploy a cluster: converge every host toward remote main — directly,
    /// or through the builder when the cluster names one.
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
    /// Enroll a host: mint a one-time medium, wait for the installer to dial
    /// and prove it, then send its identity and closure #1 over one stream.
    Enroll {
        /// The host as `<cluster-dir>/<host>`, e.g. `clusters/dev/local-server`
        /// — the same shape its identity derives from.
        target: PathBuf,
        /// Path to the seed — identity is derived, never carried.
        #[arg(long)]
        seed: PathBuf,
        /// Where to write the medium image (default: `/tmp/enroll-<host>.img`).
        #[arg(long)]
        medium: Option<PathBuf>,
    },
    /// Bridge stdin/stdout to a host's sshd over the mesh — an ssh
    /// ProxyCommand. Seedless: reads the committed lock, dials no seed.
    ///
    /// Usage: ssh -o ProxyCommand='palm ssh clusters/dev/%n' dyl@<host>
    Ssh {
        /// The host as `<cluster-dir>/<host>`, e.g. `clusters/dev/local-server`.
        target: PathBuf,
    },
    /// Rotate the seed: reseal every secret and re-lock every cluster under
    /// the new one. Commit, push, and deploy afterward; hosts palm cannot
    /// converge directly re-enroll — identity keys never ride the log.
    Rotate {
        /// Any cluster directory in the repo; rotation acts on the whole repo.
        #[arg(long)]
        cluster: PathBuf,
        /// The seed being retired.
        #[arg(long)]
        seed: PathBuf,
        /// The seed taking over.
        #[arg(long)]
        new_seed: PathBuf,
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

/// `<cluster-dir>/<host>` — one target, the same shape identity derives from.
fn split_target(target: &std::path::Path) -> Result<(PathBuf, String)> {
    let host = target
        .file_name()
        .and_then(|h| h.to_str())
        .filter(|h| !h.is_empty())
        .context("target must end in a host name (<cluster-dir>/<host>)")?
        .to_string();
    let cluster = target
        .parent()
        .filter(|c| !c.as_os_str().is_empty())
        .context("target must carry a cluster directory (<cluster-dir>/<host>)")?
        .to_path_buf();
    Ok((cluster, host))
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
            target,
            seed,
            medium,
        } => {
            let (cluster, host) = split_target(&target)?;
            let seed = Seed::load(&seed)?;
            enroll::run(&seed, &cluster, &host, medium.as_deref())
        }
        Cmd::Ssh { target } => {
            let (cluster, host) = split_target(&target)?;
            ssh::run(&cluster, &host)
        }
        Cmd::Rotate {
            cluster,
            seed,
            new_seed,
        } => {
            let old = Seed::load(&seed)?;
            let new = Seed::load(&new_seed)?;
            rotate::run(&old, &new, &cluster)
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
