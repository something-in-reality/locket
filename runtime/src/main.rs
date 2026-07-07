//! `012-runtime`: read one config, host one app component on one topic, commit on Ok — forever.

use std::io::IsTerminal;
use std::path::Path;

use anyhow::{Context, Result};
use runtime::config::Config;
use runtime::consume::{self, Outcome};
use runtime::host::Runtime;

#[tokio::main]
async fn main() -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::builder()
        .with_default_directive(tracing::level_filters::LevelFilter::INFO.into())
        .from_env_lossy();
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .without_time()
        .init();

    let path = std::env::args_os()
        .nth(1)
        .context("usage: 012-runtime <config.toml>")?;
    let cfg = Config::load(Path::new(&path))?;

    let log = event_log::Log::open(&cfg.log)
        .await
        .with_context(|| format!("open log at {}", cfg.log))?;
    let host = Runtime::load(&cfg.component, log.clone(), cfg.produce.clone())?;
    tracing::info!(app = %cfg.app, topic = %cfg.topic, log = %cfg.log, "runtimed up");

    // take = 0: tail forever. The loop returns only on park.
    if let Outcome::Parked { offset } = consume::run(&cfg.app, &log, &host, &cfg.topic, 0).await? {
        tracing::error!(app = %cfg.app, offset, "consumer parked; unit degraded (fix the app, ship the hash)");
        // Stay resident so the unit is visibly degraded, not gone.
        std::future::pending::<()>().await;
    }
    Ok(())
}
