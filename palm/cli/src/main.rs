//! palm — the operator's tool over a cluster-data repo. The verb semantics
//! are the crate doc of `palm`; this binary is their thin front.

use std::path::{Path, PathBuf};
use std::process::Command;

use std::io::IsTerminal;

use anyhow::{Context, Result, bail};
use builder::proc::run;
use clap::{Parser, Subcommand};
use palm::Seed;
use palm::manifest::AppName;

#[derive(Parser)]
#[command(
    name = "palm",
    version,
    disable_help_subcommand = true,
    about = "Author a cluster-data repo, ship it, and stand its hosts up on the mesh",
    long_about = "palm reads a cluster-data repo and acts on it.\n\n\
        Validate: check                  — seedless; what CI runs.\n\
        Produce:  build <cluster>/<host> — a local stamped image.\n\
        Ship:     apply, release         — author and push the lock; publish the build fact.\n\
        Operate:  status                 — readiness off the log.\n\
        Author:   new, secret, update    — scaffold an app, seal secrets, refresh the pin.\n\
        Maintain: rotate                 — move custody to a new seed.\n\n\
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
    /// Produce one host's stamped disk image, locally.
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
    /// Scaffold an app repo from the belmont app template.
    New {
        /// The app's name — lowercase, digits, dashes.
        name: String,
        /// Where to create it (default: `./<name>`).
        #[arg(long)]
        dir: Option<PathBuf>,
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

/// The belmont app template and the placeholder name it scaffolds under.
const APP_TEMPLATE: &str = "github:012-dev/belmont#app";
const PLACEHOLDER: &str = "app-template";

fn app_name(name: &str) -> Result<AppName> {
    AppName::try_from(name.to_string()).context("invalid app name")
}

/// Rewrite the template's placeholder to the app's name. The scaffold plants
/// one sentinel — the crate name `app-template` — at every name/schema/wasm
/// site, so a single literal replace lands the name in each shape.
fn substitute(text: &str, name: &str) -> String {
    text.replace(PLACEHOLDER, name)
}

/// Scaffold an app repo: create the dir, apply the template, substitute the
/// app name, and initialise git with one commit.
fn new(name: &str, dir: Option<&Path>) -> Result<()> {
    let name = app_name(name)?;
    let dir = dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(name.as_str()));

    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    println!("created {}", dir.display());

    run(
        Command::new("nix")
            .current_dir(&dir)
            .args(["flake", "init", "-t", APP_TEMPLATE]),
        "nix flake init",
    )?;

    // Name the app at every site the scaffold carries the placeholder: the
    // crate (Cargo.toml/lock) and the manifest's name and schema (app.toml).
    for file in ["Cargo.toml", "Cargo.lock", "app.toml"] {
        let path = dir.join(file);
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let subbed = substitute(&text, name.as_str());
        if subbed != text {
            std::fs::write(&path, subbed).with_context(|| format!("writing {}", path.display()))?;
        }
    }
    println!("template applied → {name}");

    run(
        Command::new("git").arg("-C").arg(&dir).arg("init"),
        "git init",
    )?;
    run(
        Command::new("git").arg("-C").arg(&dir).args(["add", "-A"]),
        "git add",
    )?;
    run(
        Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["commit", "-m", "init"]),
        "git commit",
    )?;
    println!("git initialized");
    Ok(())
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
        Cmd::New { name, dir } => new(&name, dir.as_deref()),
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
                    "{} does not end in .secret — only .secret is sealed",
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
                            "no plaintext — pipe it on stdin, pass --secret, \
                             or --reseal the existing file"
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
                let plain = palm::secrets::open(&old, &sealed)
                    .with_context(|| format!("{} — sealed to the old seed?", path.display()))?;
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

#[cfg(test)]
mod tests {
    use super::{app_name, substitute};

    #[test]
    fn app_name_takes_kebab_and_refuses_the_rest() {
        for ok in ["collector", "data-collector", "app0"] {
            assert!(app_name(ok).is_ok(), "{ok} should be a valid app name");
        }
        for bad in ["Collector", "data_collector", "app name", "", "app/x"] {
            assert!(app_name(bad).is_err(), "{bad} should be refused");
        }
    }

    // The scaffold's placeholder must land the app name in every shape a
    // template file carries.
    #[test]
    fn substitute_lands_the_name_in_every_shape() {
        let scaffold = "\
name = \"app-template\"       # crate (Cargo.toml)
name = \"app-template\"       # manifest (app.toml)
schema = \"app-template\"
component = \"lib/app-template.wasm\"
# A 012 app — prose keeps the bare word.
";
        let out = substitute(scaffold, "data-collector");
        assert!(
            out.contains("name = \"data-collector\""),
            "crate/manifest name"
        );
        assert!(out.contains("schema = \"data-collector\""), "schema name");
        assert!(out.contains("lib/data-collector.wasm"), "wasm filename");
        assert!(out.contains("A 012 app"), "prose untouched");
        assert!(!out.contains("app-template"), "no placeholder survives");
    }
}
