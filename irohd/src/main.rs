mod config;
mod network;
mod tunnel;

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

    let mut router = None;
    if let Some(log) = &config.log {
        if log.host == config.host {
            router = Some(tunnel::serve(endpoint.clone(), log.addr));
            tracing::info!(addr = %log.addr, "serving the log");
        } else {
            let to = roster
                .addr_of(&log.host)
                .with_context(|| format!("log host `{}` is not in the roster", log.host))?;
            let listener = tokio::net::TcpListener::bind(log.addr)
                .await
                .with_context(|| format!("binding the log socket at {}", log.addr))?;
            tokio::spawn(tunnel::run(endpoint.clone(), listener, to));
            tracing::info!(addr = %log.addr, to = %log.host, "tunnelling the log");
        }
    }

    let mut term = signal(SignalKind::terminate()).context("installing SIGTERM handler")?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
    if let Some(router) = router {
        router.shutdown().await.ok();
    }
    endpoint.close().await;
    Ok(())
}
