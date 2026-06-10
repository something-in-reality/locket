use std::path::Path;

use anyhow::{Context, Result};
use hostd::config::Config;
use hostd::runtime::ControlHost;
use iroh::protocol::Router;
use tokio::signal::unix::{SignalKind, signal};

#[tokio::main]
async fn main() -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let path = std::env::args_os()
        .nth(1)
        .context("usage: hostd <config.toml>")?;
    let config = Config::load(Path::new(&path))?;
    let secret = mesh::load_secret_key(&config.key)?;
    let roster = config.roster()?;

    let endpoint = mesh::endpoint(secret, roster.relay.as_ref()).await?;
    tracing::info!(host = config.host, id = %endpoint.id(), "joined the mesh");

    let control = ControlHost::new(
        &config.component,
        config.host.clone(),
        endpoint.clone(),
        roster,
    )?;
    let router = Router::builder(endpoint)
        .accept(mesh::ALPN, control)
        .spawn();

    let mut term = signal(SignalKind::terminate()).context("installing SIGTERM handler")?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
    router.shutdown().await.context("shutting down router")?;
    Ok(())
}
