//! palm — the operator's tool over a cluster-data repo. The verb semantics
//! are the crate doc of `palm`; this binary is their thin front.

use std::path::PathBuf;

use std::io::IsTerminal;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use palm::Seed;

#[derive(Parser)]
#[command(
    name = "palm",
    version,
    disable_help_subcommand = true,
    about = "Author a cluster-data repo, ship it, and stand its hosts up on the mesh",
    long_about = "palm reads a cluster-data repo and acts on it.\n\n\
        Validate: check                  — seedless; what CI runs.\n\
        Assemble: build <cluster>/<host> — one host's disk image, locally.\n\
        Ship:     apply, release         — author and push the lock; publish the build fact.\n\
        Operate:  status                 — readiness off the log.\n\
        Author:   secret, update         — seal secrets, refresh the pin.\n\
        Maintain: rotate                 — reseal every secret to a new seed.\n\n\
        Every verb but check takes --seed, the 32-byte hex root of trust."
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Validate a cluster without a seed — what a git hook runs.
    Check {
        /// The cluster directory (`<repo>/clusters/<name>`).
        #[arg(long)]
        cluster: PathBuf,
    },
    /// Build one host's disk image, locally.
    Build {
        /// `<cluster-dir>/<host>` — the host whose disk to assemble.
        target: String,
        /// Also build the host's closure into the image's pool, so its
        /// first convergence reads no bytes off the mesh.
        #[arg(long)]
        with_closure: bool,
        /// Where to write the image. The file carries the host's identity:
        /// without this, palm refuses to write into a git worktree.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Path to the seed — the credential and topology derive from it.
        #[arg(long)]
        seed: PathBuf,
    },
    /// Author the lock, validate it, converge the cloud, commit and push.
    Apply {
        /// The cluster directory (`<repo>/clusters/<name>`).
        #[arg(long)]
        cluster: PathBuf,
        /// The directory holding the images `palm build` wrote. A cloud
        /// host's image resolves from `<host>.img` here; without this every
        /// image is the one the lock already records. Apply never builds one.
        #[arg(long)]
        images: Option<PathBuf>,
        /// Path to the seed — secrets validation derives recipients from it.
        #[arg(long)]
        seed: PathBuf,
    },
    /// Publish the build fact for remote main; the cluster takes it from
    /// there.
    Release {
        /// The cluster directory (`<repo>/clusters/<name>`).
        #[arg(long)]
        cluster: PathBuf,
        /// Path to the seed — topology, the dial and the log credential
        /// derive from it.
        #[arg(long)]
        seed: PathBuf,
    },
    /// Readiness: the latest converge outcome per host, off the log.
    Status {
        /// The cluster directory (`<repo>/clusters/<name>`).
        #[arg(long)]
        cluster: PathBuf,
        /// Path to the seed — the dial and the log credential derive from it.
        #[arg(long)]
        seed: PathBuf,
    },
    /// Seal a `.secret` — or reseal one in place — to its placement's hosts.
    Secret {
        /// The `.secret` file (inside a root's `home/` or `root/` tree).
        #[arg(long)]
        path: PathBuf,
        /// Any cluster directory of the repo; placement is read across all
        /// of its clusters.
        #[arg(long)]
        cluster: PathBuf,
        /// The plaintext; read from stdin when omitted — that keeps it out
        /// of shell history and process listings.
        #[arg(long, conflicts_with = "reseal")]
        secret: Option<String>,
        /// Reseal the existing sealed file in place to its current
        /// recipient set — what a placement change asks for.
        #[arg(long)]
        reseal: bool,
        /// Path to the seed — recipients derive from it.
        #[arg(long)]
        seed: PathBuf,
    },
    /// Reseal every secret and re-author every lock under a new seed.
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
    /// Refresh the cluster's nixpkgs pin to its branch's newest revision.
    Update {
        /// The cluster directory (`<repo>/clusters/<name>`).
        #[arg(long)]
        cluster: PathBuf,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    // stdout is the product report; diagnostics ride stderr, quiet by default.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::builder()
                .with_default_directive(tracing::level_filters::LevelFilter::WARN.into())
                .from_env_lossy(),
        )
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .without_time()
        .init();

    match cli.cmd {
        Cmd::Check { cluster } => palm::check::check(&cluster),
        Cmd::Secret {
            path,
            cluster,
            secret,
            reseal,
            seed,
        } => {
            let seed = Seed::load(&seed)?;
            let (repo, _) = palm::resolve::locate(&cluster)?;
            if path.extension().is_none_or(|x| x != "secret") {
                bail!(
                    "{} does not end in `.secret`; palm seals only `.secret` files — \
                     pass the path of the file to seal",
                    path.display()
                );
            }
            if reseal {
                palm::secrets::reseal(&seed, &repo, &path)?;
                println!("resealed in place → {}", path.display());
                return Ok(());
            }
            let plain: zeroize::Zeroizing<Vec<u8>> = match secret {
                Some(s) => zeroize::Zeroizing::new(s.into_bytes()),
                // Piped plaintext stays out of history and process listings.
                None => {
                    if std::io::stdin().is_terminal() {
                        bail!(
                            "stdin is a terminal and no plaintext was given — pipe the \
                             plaintext on stdin, pass --secret, or pass --reseal to reseal \
                             the existing file"
                        );
                    }
                    let mut buf = zeroize::Zeroizing::new(Vec::new());
                    std::io::Read::read_to_end(&mut std::io::stdin(), &mut buf)
                        .context("reading plaintext from stdin")?;
                    buf
                }
            };
            let sealed = palm::secrets::seal(&seed, &repo, &path, &plain)?;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
            std::fs::write(&path, sealed).with_context(|| format!("writing {}", path.display()))?;
            println!("sealed → {}", path.display());
            Ok(())
        }
        Cmd::Rotate {
            cluster,
            seed,
            new_seed,
        } => {
            let old = Seed::load(&seed)?;
            let new = Seed::load(&new_seed)?;
            let (repo, _) = palm::resolve::locate(&cluster)?;
            let mut count = 0usize;
            for path in palm::secrets::all_secrets(&repo)? {
                let sealed =
                    std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
                let plain = palm::secrets::open(&old, &sealed).with_context(|| {
                    format!("opening {} with the seed being retired", path.display())
                })?;
                std::fs::write(&path, palm::secrets::seal(&new, &repo, &path, &plain)?)
                    .with_context(|| format!("resealing {}", path.display()))?;
                count += 1;
            }
            println!(
                "resealed {count} secrets to the new seed — every identity moved with it; \
                 run palm apply per cluster to re-pin, and re-image the hosts"
            );
            Ok(())
        }
        Cmd::Build {
            target,
            with_closure,
            out,
            seed,
        } => {
            let seed = Seed::load(&seed)?;
            let target: palm::build::Target = target.parse()?;
            palm::build::run(&seed, &target, with_closure, out.as_deref())
        }
        Cmd::Apply {
            cluster,
            images,
            seed,
        } => {
            let seed = Seed::load(&seed)?;
            palm::apply::run(&seed, &cluster, images.as_deref())
        }
        Cmd::Release { cluster, seed } => {
            let seed = Seed::load(&seed)?;
            palm::release::run(&seed, &cluster)
        }
        Cmd::Status { cluster, seed } => {
            let seed = Seed::load(&seed)?;
            palm::status::run(&seed, &cluster)
        }
        Cmd::Update { cluster } => palm::apply::update(&cluster),
    }
}
