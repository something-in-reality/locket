mod config;
mod mesh;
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
        .context("usage: 012-member <config.toml>")?;
    let config = Config::load(Path::new(&path))?;
    let secret = mesh::load_secret_key(&config.key)?;
    let roster = config.roster()?;
    // The key is the identity; the name is the roster's word for it.
    let name = roster.identify(secret.public())?.name.clone();

    let endpoint = mesh::endpoint(secret, roster.relay.as_ref()).await?;
    info!(member = %name, id = %endpoint.id(), "joined the mesh");

    // Every member carries ssh over the mesh; a member running a cluster
    // service (log, database) serves its ALPN, every other member carries the
    // same loopback address to it. All ride one router — an endpoint accepts
    // a single ALPN set.
    let mut forwards = vec![
        (ssh::ALPN, ssh::ADDR),
        (tunnel::DELIVER_ALPN, tunnel::DELIVER_ADDR),
    ];
    for (service_name, alpn, service) in [
        ("log", tunnel::LOG_ALPN, &config.log),
        ("database", tunnel::DATABASE_ALPN, &config.database),
    ] {
        let Some(service) = service else { continue };
        if service.host == name {
            forwards.push((alpn, service.addr));
            info!(service = service_name, addr = %service.addr, "serving");
        } else {
            let to = roster.addr_of(&service.host).with_context(|| {
                format!(
                    "{service_name} host `{}` is not in the roster",
                    service.host
                )
            })?;
            let listener = tokio::net::TcpListener::bind(service.addr)
                .await
                .with_context(|| {
                    format!("binding the {service_name} socket at {}", service.addr)
                })?;
            tokio::spawn(tunnel::run(endpoint.clone(), listener, to, alpn));
            info!(service = service_name, addr = %service.addr, to = %service.host, "tunnelling");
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
