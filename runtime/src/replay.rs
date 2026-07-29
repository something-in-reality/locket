//! `belmont-replay <app-dir> <component.wasm>`: replay the app's fixtures through the real host
//! and diff the transcripts. `UPDATE_TRANSCRIPT=1` rewrites them — a deliberate act, reviewed
//! like a schema change.

use std::io::IsTerminal;
use std::path::Path;

use anyhow::{Context, Result};

#[tokio::main]
async fn main() -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::builder()
        .with_default_directive(tracing::level_filters::LevelFilter::WARN.into())
        .from_env_lossy();
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .without_time()
        .init();

    let mut args = std::env::args_os().skip(1);
    let (Some(app), Some(component)) = (args.next(), args.next()) else {
        anyhow::bail!("usage: belmont-replay <app-dir> <component.wasm>");
    };
    let update = std::env::var_os("UPDATE_TRANSCRIPT").is_some();
    runtime::harness::run(Path::new(&app), Path::new(&component), update)
        .await
        .context("fixture replay")
}
