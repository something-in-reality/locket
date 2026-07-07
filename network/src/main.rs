mod config;
mod network;
mod ssh;
mod tunnel;

use std::io::IsTerminal;
use std::path::Path;

use anyhow::{Context, Result};
use config::Config;
use tokio::signal::unix::{SignalKind, signal};
use tracing::info;

#[tokio::main]
async fn main() -> Result<()> {
    // Diagnostics to stderr; the sink stamps arrivals, so no emitter clock.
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
        .context("usage: network <config.toml>")?;
    let config = Config::load(Path::new(&path))?;
    let secret = network::load_secret_key(&config.key)?;
    let roster = config.roster()?;

    let endpoint = network::endpoint(secret, roster.relay.as_ref()).await?;
    info!(host = %config.host, id = %endpoint.id(), "joined the network");

    // Every host carries ssh over the mesh; a host running a cluster service
    // (log, cache, database) serves its ALPN, every other host carries the same
    // loopback address to it. All ride one router — an endpoint accepts a
    // single ALPN set.
    let mut forwards = vec![
        (ssh::ALPN, ssh::ADDR),
        (tunnel::DELIVER_ALPN, tunnel::DELIVER_ADDR),
    ];
    for (name, alpn, service) in [
        ("log", tunnel::LOG_ALPN, &config.log),
        ("cache", tunnel::CACHE_ALPN, &config.cache),
        ("database", tunnel::DATABASE_ALPN, &config.database),
    ] {
        let Some(service) = service else { continue };
        if service.host == config.host {
            forwards.push((alpn, service.addr));
            info!(service = name, addr = %service.addr, "serving");
        } else {
            let to = roster
                .addr_of(&service.host)
                .with_context(|| format!("{name} host `{}` is not in the roster", service.host))?;
            let listener = tokio::net::TcpListener::bind(service.addr)
                .await
                .with_context(|| format!("binding the {name} socket at {}", service.addr))?;
            tokio::spawn(tunnel::run(endpoint.clone(), listener, to, alpn));
            info!(service = name, addr = %service.addr, to = %service.host, "tunnelling");
        }
    }
    let router = tunnel::serve(endpoint.clone(), forwards);
    info!(addr = %ssh::ADDR, "serving ssh");

    let mut term = signal(SignalKind::terminate()).context("installing SIGTERM handler")?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
    router.shutdown().await.ok();
    endpoint.close().await;
    Ok(())
}
