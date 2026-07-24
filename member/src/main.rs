//! 012-member — the member daemon: one endpoint owning the mesh and every
//! role the cluster's facts hand this host — converge, build, deliver, the
//! at-home service bridges. `--enroll` is its enrollment mode, alive only in
//! the installer images. The seed never comes here.

mod build;
mod config;
mod converge;
mod deliver;
mod enroll;
mod log;
mod mesh;
mod ssh;
mod tunnel;

use std::io::IsTerminal;
use std::path::Path;

use anyhow::{Context, Result, bail};
use config::Config;
use iroh::protocol::Router;
use tokio::signal::unix::{SignalKind, signal};
use tracing::{info, warn};

const USAGE: &str = "usage: 012-member <config.toml> | 012-member --enroll <disk|metadata>";

#[tokio::main]
async fn main() -> Result<()> {
    // Diagnostics to stderr; the sink stamps arrivals, so no emitter clock.
    let mut filter = tracing_subscriber::EnvFilter::builder()
        .with_default_directive(tracing::level_filters::LevelFilter::INFO.into())
        .from_env_lossy();
    // The log's tcp client ERRORs `stream_id_not_found` on every poll of a topic
    // no producer has touched yet — upstream of the resilient consume loop, which
    // already reports failures. ERROR is tracing's least verbose level, so the
    // only per-module silencer is `off`; RUST_LOG restores it for debugging.
    if std::env::var_os("RUST_LOG").is_none() {
        filter = filter.add_directive("iggy::tcp::tcp_client=off".parse()?);
    }
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .without_time()
        .init();

    let mut args = std::env::args_os().skip(1);
    let first = args.next().context(USAGE)?;
    if first == "--enroll" {
        let carrier = args.next().and_then(|s| s.into_string().ok());
        if args.next().is_some() {
            bail!("{USAGE}");
        }
        // The carrier is the image's word, never probed: the installer ISO
        // says disk, the cloud member image says metadata.
        let carrier: enroll::Carrier = carrier
            .context("--enroll names the image's carrier: disk or metadata")?
            .parse()?;
        return enroll::run(carrier).await;
    }
    if args.next().is_some() {
        bail!("{USAGE}");
    }

    let config = Config::load(Path::new(&first))?;
    let secret = mesh::load_secret_key(&config.key)?;
    let roster = config.roster()?;
    // The key is the identity; the name is the roster's word for it.
    let name = roster.identify(secret.public())?.name.clone();

    let endpoint = mesh::endpoint(secret, roster.relay.as_ref()).await?;
    info!(member = %name, id = %endpoint.id(), "joined the mesh");

    // One router — an endpoint accepts a single ALPN set: ssh on every
    // member, deliver wherever the key is known, and each cluster service
    // only at its home, the foreign protocol adapted at its host. Everyone
    // else speaks the service's wire across the mesh; no loopback carry for
    // the log remains.
    let mut router = Router::builder(endpoint.clone());
    router = router.accept(ssh::ALPN, tunnel::Forward::to(ssh::ADDR));
    match &config.deliver_key {
        Some(key) => {
            let door = deliver::Door::new(deliver::verifying_key(key)?);
            router = router.accept(deliver::ALPN, door);
        }
        // A closure predating the deliver fact: refuse pushes rather than
        // accept them unverified.
        None => warn!("no deliver key in the config — pushed secrets refused"),
    }
    if let Some(log) = &config.log
        && log.host == name
    {
        router = router.accept(event_log::ALPN, tunnel::Forward::to(log.addr));
        info!(service = "log", addr = %log.addr, "serving");
    }
    if let Some(database) = &config.database {
        if database.host == name {
            router = router.accept(tunnel::DATABASE_ALPN, tunnel::Forward::to(database.addr));
            info!(service = "database", addr = %database.addr, "serving");
        } else {
            let to = roster.addr_of(&database.host).with_context(|| {
                format!("database host `{}` is not in the roster", database.host)
            })?;
            let listener = tokio::net::TcpListener::bind(database.addr)
                .await
                .with_context(|| format!("binding the database socket at {}", database.addr))?;
            tokio::spawn(tunnel::run(
                endpoint.clone(),
                listener,
                to,
                tunnel::DATABASE_ALPN,
            ));
            info!(service = "database", addr = %database.addr, to = %database.host, "tunnelling");
        }
    }
    let router = router.spawn();
    info!(addr = %ssh::ADDR, "serving ssh");

    let mut term = signal(SignalKind::terminate()).context("installing SIGTERM handler")?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
        result = roles(&endpoint, &roster, &name, &config) => result?,
    }
    router.shutdown().await.ok();
    endpoint.close().await;
    Ok(())
}

/// The roles this member's roster name carries: every member converges its
/// own deploys; the cluster's named builder also builds. Returns only when a
/// loop dies — the process restarts onto its committed offsets.
async fn roles(
    endpoint: &mesh::Endpoint,
    roster: &mesh::Roster,
    name: &str,
    config: &Config,
) -> Result<()> {
    let Some(service) = &config.log else {
        warn!("no log in the config — not consuming deploys");
        return std::future::pending().await;
    };
    let builder = config
        .builder
        .as_ref()
        .is_some_and(|b| b.hosts.iter().any(|h| h == name));
    if builder {
        let log = log::open(endpoint, roster, name, service).await?;
        let host = name.to_string();
        tokio::spawn(async move {
            if let Err(e) = build::run(log, host).await {
                warn!(error = format!("{e:#}"), "the build loop died");
            }
        });
    }
    let log = log::open(endpoint, roster, name, service).await?;
    converge::run(&log, name).await
}
