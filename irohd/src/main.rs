mod config;
mod network;

use std::path::Path;

use anyhow::{Context, Result};
use config::Config;
use tokio::signal::unix::{SignalKind, signal};

#[tokio::main]
async fn main() -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let path = std::env::args_os()
        .nth(1)
        .context("usage: irohd <config.toml>")?;
    let config = Config::load(Path::new(&path))?;
    let secret = network::load_secret_key(&config.key)?;
    let roster = config.roster()?;

    let endpoint = network::endpoint(secret, roster.relay.as_ref()).await?;
    tracing::info!(host = config.host, id = %endpoint.id(), "joined the network");

    let mut term = signal(SignalKind::terminate()).context("installing SIGTERM handler")?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
    endpoint.close().await;
    Ok(())
}
