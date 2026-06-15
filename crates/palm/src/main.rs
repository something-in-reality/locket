//! palm — scaffolds a new 012 application. The last imperative verb: deploy
//! and status moved to the reconciler and the mesh. `new` becomes a flake
//! template next, and palm the binary dissolves.

use anyhow::Result;
use clap::{Parser, Subcommand};

mod scaffold;

#[derive(Parser)]
#[command(name = "palm", version, about = "palm — scaffolds a 012 application")]
struct Cli {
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
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::New { name } => scaffold::scaffold(&name),
    }
}
