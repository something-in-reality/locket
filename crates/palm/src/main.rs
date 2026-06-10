//! palm — the one door to the cluster.
//!
//! Two commands, by design: `deploy` reconciles the cluster toward its
//! declared shape; `status` asks the live mesh what shape it actually has.
//! Everything else is a library, not a verb.

use anyhow::Result;
use clap::{Parser, Subcommand};

mod effects;
mod identity;
mod worldgen;

#[derive(Parser)]
#[command(
    name = "palm",
    version,
    about = "palm — reads the cluster data, produces the machines"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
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
    match cli.cmd {
        Cmd::Deploy { cluster } => {
            let seed = identity::Seed::load()?;
            let mut generated = worldgen::plan(cluster.as_deref())?;
            if effects::mint_identities(&generated, &seed)? > 0 {
                generated = worldgen::plan(cluster.as_deref())?;
            }
            effects::commit_world(&generated)?;
            generated.report();
            anyhow::bail!("deploy transport is not implemented yet")
        }
        Cmd::Status { cluster } => {
            let generated = worldgen::plan(cluster.as_deref())?;
            effects::commit_world(&generated)?;
            generated.report();
            anyhow::bail!("status is not implemented yet")
        }
    }
}
