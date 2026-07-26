//! palm — the operator's tool over a cluster-data repo: author the lock, ship
//! it to remote main, and stand hosts up on the mesh. One binary; each
//! subcommand is one verb of that workflow.

use std::io::{IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use palm::converge::{build, status};
use palm::lock::resolve;
use palm::mesh::{enroll, ssh};
use palm::repo::push;
use palm::seed::{rotate, secret};
use palm::{AppName, Seed};

#[derive(Parser)]
#[command(
    name = "palm",
    version,
    disable_help_subcommand = true,
    about = "Author a cluster-data repo, ship it, and stand its hosts up on the mesh",
    long_about = "palm reads a cluster-data repo and acts on it.\n\n\
        Author:  new, secret, check — scaffold an app, seal secrets, validate locally.\n\
        Ship:    push, build        — release remote main; members converge from the log.\n\
        Operate: enroll, ssh, status — provision a host, reach its shell, read the plane.\n\
        Maintain: rotate            — reseal the whole repo under a new seed.\n\n\
        Most verbs take --seed, the 32-byte hex root of trust; check and ssh\n\
        need none."
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Scaffold an app repo from the belmont app template.
    ///
    /// Creates the directory, applies `#app`, substitutes the app name, and
    /// makes the first commit.
    New {
        /// The app's name — lowercase, digits, dashes (the crate/host grammar).
        name: String,
        /// Where to create it (default: `./<name>`).
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// The latest converge outcome per host, folded from the status topic.
    ///
    /// Reads the committed lock and authenticates as the operator reader
    /// derived from the seed.
    Status {
        /// The cluster directory (`<repo>/clusters/<name>`).
        #[arg(long)]
        cluster: PathBuf,
        /// Path to the seed — the operator reader credential derives from it.
        #[arg(long)]
        seed: PathBuf,
    },
    /// Seal plaintext into a `.secret` a feature tree carries.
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
    /// Validate a cluster without a seed — what a git hook runs.
    Check {
        /// The cluster directory (`<repo>/clusters/<name>`); the data repo
        /// derives from it.
        #[arg(long)]
        cluster: PathBuf,
    },
    /// Release remote main — the plane's one trigger.
    ///
    /// Re-authors every cluster, commits, pushes with the sealed credential,
    /// publishes the Build fact, delivers secrets to born hosts, and
    /// converges cloud resources; members converge themselves from the log.
    Push {
        /// The cluster directory (`<repo>/clusters/<name>`); the data repo
        /// derives from it.
        #[arg(long)]
        cluster: PathBuf,
        /// Path to the seed — the push credential is sealed to it.
        #[arg(long)]
        seed: PathBuf,
    },
    /// Build from remote main, touching no machine.
    ///
    /// Every artifact corresponds to a rev on remote main; the working tree is
    /// not a source.
    Build {
        /// The cluster directory (`<repo>/clusters/<name>`); the data repo
        /// derives from it.
        #[arg(long)]
        cluster: PathBuf,
        /// Path to the seed — the lock's identity facts are derived from it.
        #[arg(long)]
        seed: PathBuf,
        /// Which output form to render.
        #[arg(long = "as", value_name = "ARTIFACT")]
        artifact: Artifact,
        /// Build only this host.
        #[arg(long)]
        host: Option<String>,
    },
    /// Provision a host from the installer image over one mesh stream.
    ///
    /// Mints a one-time medium, waits for the installer to dial and prove it,
    /// then sends the host's identity and closure #1.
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
    /// Bridge to a host's sshd over the mesh (an ssh ProxyCommand).
    ///
    /// Seedless: reads the committed lock.
    /// Usage: ssh -o ProxyCommand='palm ssh clusters/dev/%n' dyl@<host>
    Ssh {
        /// The host as `<cluster-dir>/<host>`, e.g. `clusters/dev/local-server`.
        target: PathBuf,
    },
    /// Reseal every secret and re-lock every cluster under a new seed.
    ///
    /// Commit and push afterward — the ceremony delivers the new values;
    /// hosts whose identity must change re-enroll — identity keys never
    /// ride the log.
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
}

/// The output forms `build --as` names; a CLI mirror of `build::Artifact`.
#[derive(Clone, Copy, clap::ValueEnum)]
enum Artifact {
    /// The host's toplevel.
    Closure,
    /// A disk image written to the machine's own disk.
    Image,
    /// kernel + initrd + cmdline, loaded into RAM.
    Bundle,
}

impl From<Artifact> for build::Artifact {
    fn from(a: Artifact) -> Self {
        match a {
            Artifact::Closure => build::Artifact::Closure,
            Artifact::Image => build::Artifact::Image,
            Artifact::Bundle => build::Artifact::Bundle,
        }
    }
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

/// The belmont app template and the placeholder name it scaffolds under.
const APP_TEMPLATE: &str = "github:012-dev/belmont#app";
const PLACEHOLDER: &str = "app-template";

fn app_name(name: &str) -> Result<AppName> {
    AppName::try_from(name.to_string()).context("invalid app name")
}

/// Rewrite the template's placeholder to the app's name. The scaffold plants one
/// sentinel — the crate name `app-template` — at every name/schema/wasm site, so a
/// single literal replace lands the name in each shape.
fn substitute(text: &str, name: &str) -> String {
    text.replace(PLACEHOLDER, name)
}

/// Scaffold an app repo: create the dir, apply the template, substitute the
/// app name, and initialise git with one commit. One product line per fact.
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

    // Name the app at every site the scaffold carries the placeholder: the crate
    // (Cargo.toml/lock) and the manifest's name and schema (app.toml). flake.nix
    // needs none — buildApp reads the name from Cargo.toml.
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

/// Run a scaffold shell-out to completion, bailing on a nonzero exit.
fn run(cmd: &mut Command, what: &str) -> Result<()> {
    let status = cmd.status().with_context(|| format!("running {what}"))?;
    if !status.success() {
        bail!("{what} exited with {status}");
    }
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    // stdout is the product report; diagnostics ride stderr, quiet by default.
    let mut filter = tracing_subscriber::EnvFilter::builder()
        .with_default_directive(tracing::level_filters::LevelFilter::WARN.into())
        .from_env_lossy();
    // The ssh bridge shares the user's terminal mid-session, so the whole
    // transport substrate under iroh (noq_udp sendmsg errors, netwatch/portmapper
    // route churn) would overlay the shell. Raise the floor to ERROR unless
    // RUST_LOG asks otherwise; palm reports its own errors through the exit path.
    if matches!(cli.cmd, Cmd::Ssh { .. }) && std::env::var_os("RUST_LOG").is_none() {
        filter = filter.add_directive(tracing::level_filters::LevelFilter::ERROR.into());
    }
    // The log's tcp client ERRORs `stream_id_not_found` before the cluster's
    // first publish; `palm status` would echo it ahead of its own error
    // handling. ERROR is tracing's least verbose level, so the only per-module
    // silencer is `off`; RUST_LOG restores it for debugging.
    if std::env::var_os("RUST_LOG").is_none() {
        filter = filter.add_directive("iggy::tcp::tcp_client=off".parse()?);
    }
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .without_time()
        .init();

    match cli.cmd {
        Cmd::New { name, dir } => new(&name, dir.as_deref()),
        Cmd::Check { cluster } => resolve::check(&cluster),
        Cmd::Status { cluster, seed } => {
            let seed = Seed::load(&seed)?;
            status::run(&seed, &cluster)
        }
        Cmd::Build {
            cluster,
            seed,
            artifact,
            host,
        } => {
            let seed = Seed::load(&seed)?;
            build::run(&seed, &cluster, artifact.into(), host.as_deref())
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
                    "{} does not end in .secret — only .secret is sealed and delivered",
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

    // The scaffold's placeholder must land the app name in every shape a template
    // file carries: the crate name, the manifest name/schema, and the wasm path.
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
