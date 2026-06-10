//! palm — the one door to the cluster.
//!
//! Three commands, by design: `new` scaffolds an application, `deploy`
//! reconciles the cluster toward its declared shape, `status` asks the live
//! mesh what shape it actually has. Everything else is a library, not a verb.

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use palm_core::{identity, worldgen};

mod effects;
mod scaffold;
mod status;

#[derive(Parser)]
#[command(
    name = "palm",
    version,
    about = "palm — reads the cluster data, produces the machines"
)]
struct Cli {
    /// Path to the cluster-data repo (defaults to the repo enclosing the cwd).
    #[arg(long, global = true)]
    data: Option<PathBuf>,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Scaffold a new 012 application (an opinionated `cargo new`).
    New {
        /// Application name ([a-z][a-z0-9-]*); becomes the directory name.
        name: String,
    },
    /// Reconcile the cluster toward its declared shape.
    Deploy {
        /// Cluster name (defaults to the sole manifest in clusters/).
        cluster: Option<String>,
    },
    /// Dial every member over the mesh and print the adjacency matrix.
    Status {
        /// Cluster name (defaults to the sole manifest in clusters/).
        cluster: Option<String>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let data = cli.data.as_deref();
    match cli.cmd {
        Cmd::New { name } => scaffold::scaffold(&name),
        Cmd::Deploy { cluster } => {
            let seed = identity::Seed::load()?;
            let mut generated = worldgen::plan(cluster.as_deref(), data)?;
            if effects::mint_identities(&generated, &seed)? > 0 {
                generated = worldgen::plan(cluster.as_deref(), data)?;
            }
            effects::commit_world(&generated)?;
            generated.report();
            anyhow::bail!("deploy transport is not implemented yet")
        }
        Cmd::Status { cluster } => {
            let generated = worldgen::plan(cluster.as_deref(), data)?;
            tokio::runtime::Runtime::new()
                .context("starting tokio")?
                .block_on(status::run(&generated.world))
        }
    }
}
