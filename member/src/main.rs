//! 012-member — the member daemon: one endpoint owning the mesh and every
//! role the cluster's facts hand this host — converge, build, deliver, the
//! at-home service bridges. `--enroll` is its first-boot mode, alive only in a
//! stamped image. The seed never comes here.

mod app;
mod bridge;
mod build;
mod config;
mod converge;
mod deliver;
mod enroll;
mod log;
mod mesh;
mod ssh;
mod store;

use std::io::IsTerminal;
use std::path::Path;

use anyhow::{Context, Result, bail};
use config::Config;
use iroh::protocol::Router;
use tokio::signal::unix::{SignalKind, signal};
use tracing::{info, warn};

const USAGE: &str = "usage: 012-member <config.toml> | 012-member --enroll <cmdline|metadata>";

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
        // The carrier is the image's word, never probed: a stamped image says
        // cmdline, a cloud member image says metadata.
        let carrier: enroll::Carrier = carrier
            .context("--enroll names the image's carrier: cmdline or metadata")?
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

    let endpoint = mesh::endpoint(secret, roster.relay.as_ref(), mesh::PORT).await?;
    info!(member = %name, id = %endpoint.id(), "joined the mesh");

    // One router — an endpoint accepts a single ALPN set: ssh on every
    // member, deliver wherever the key is known, and each cluster service
    // only at its home, the foreign protocol adapted at its host. Everyone
    // else speaks the service's wire across the mesh; no loopback carry
    // remains anywhere.
    let mut router = Router::builder(endpoint.clone());
    router = router.accept(ssh::ALPN, bridge::Forward::to(ssh::ADDR));
    match &config.deliver_key {
        Some(key) => {
            let handler = deliver::Handler::new(deliver::verifying_key(key)?);
            router = router.accept(deliver::ALPN, handler);
        }
        // A closure predating the deliver fact: refuse pushes rather than
        // accept them unverified.
        None => warn!("no deliver key in the config — pushed secrets refused"),
    }
    if let Some(log) = &config.log
        && log.host == name
    {
        router = router.accept(event_log::ALPN, bridge::Forward::to(log.addr));
        info!(service = "log", addr = %log.addr, "serving");
    }
    if let Some(database) = &config.database
        && database.host == name
    {
        router = router.accept(
            runtime::host::database::ALPN,
            bridge::Forward::to(database.addr),
        );
        info!(service = "database", addr = %database.addr, "serving");
    }
    // The store module runs on every member: it serves whatever blobs it
    // holds on iroh-blobs' own ALPN.
    let blob_store = store::Store::open(Path::new(store::STATE)).await?;
    router = router.accept(store::ALPN, blob_store.protocol());
    let router = router.spawn();
    info!(addr = %ssh::ADDR, "serving ssh");

    app::placed(&config.apps, &name);

    let mut term = signal(SignalKind::terminate()).context("installing SIGTERM handler")?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
        result = roles(&endpoint, &roster, &name, &config, &blob_store) => result?,
    }
    router.shutdown().await.ok();
    endpoint.close().await;
    Ok(())
}

/// The roles this member's roster name carries: every member converges its
/// own deploys, folds the closure and deploy topics behind its binary
/// cache, and runs GC over the fold; the cluster's named builder also builds,
/// and a declared holder replicates eagerly. Returns only when a loop dies —
/// no committed positions exist anywhere; a restarted loop replays and
/// re-derives.
async fn roles(
    endpoint: &mesh::Endpoint,
    roster: &mesh::Roster,
    name: &str,
    config: &Config,
    blob_store: &store::Store,
) -> Result<()> {
    let Some(service) = &config.log else {
        // The GC sweep stays unarmed too: without a log there is no fold,
        // and a foldless sweep must never run.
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
        let store = blob_store.clone();
        tokio::spawn(async move {
            if let Err(e) = build::run(log, host, store).await {
                warn!(error = format!("{e:#}"), "the build loop died");
            }
        });
    }

    let log = log::open(endpoint, roster, name, service).await?;
    let index = blob_store.index.clone();
    tokio::spawn(async move {
        if let Err(e) = store::fold::run(log, index).await {
            warn!(error = format!("{e:#}"), "the store fold died");
        }
    });

    // GC on every member — armed with its own log connection and the grace
    // window; the sweep aborts whenever the fold cannot complete.
    let object = config.object.as_ref();
    let grace_days = object.map_or(palm::lock::manifest::DEFAULT_GRACE_DAYS, |o| o.grace_days);
    let grace = u64::from(grace_days) * 24 * 60 * 60 * 1_000_000;
    let log = log::open(endpoint, roster, name, service).await?;
    blob_store.arm(store::gc::Sweep {
        log,
        blobs: blob_store.blobs.clone(),
        grace,
    });

    let sources = sources(config, roster, name);

    // A declared holder eagerly fetches every rooted blob it lacks, from the
    // builder or another holder — location from the roster, never a fact.
    if object.is_some_and(|o| o.hosts.iter().any(|h| h == name)) {
        if sources.is_empty() {
            warn!("declared holder with no other source — replication idle");
        } else {
            info!(sources = sources.len(), "replicating as a declared holder");
            tokio::spawn(store::replicate::run(
                blob_store.clone(),
                endpoint.clone(),
                sources.clone(),
            ));
        }
    }
    let listener = tokio::net::TcpListener::bind(store::cache::ADDR)
        .await
        .with_context(|| format!("binding the binary cache at {}", store::cache::ADDR))?;
    let cache = store::cache::Cache::new(blob_store.clone(), endpoint.clone(), sources);
    tokio::spawn(async move {
        if let Err(e) = store::cache::serve(listener, cache).await {
            warn!(error = format!("{e:#}"), "the binary cache died");
        }
    });
    info!(addr = %store::cache::ADDR, "serving the binary cache");

    let log = log::open(endpoint, roster, name, service).await?;
    converge::run(&log, name).await
}

/// Where blobs come from, in the order to ask: the builder, then the declared
/// holders, never this member. The holder's eager replication and the cache's
/// read-through ask the same question, so they read the same answer — a
/// holder is a member whose whole job is to hold, and a builder that is down
/// must not be the reason nothing can be substituted.
fn sources(config: &Config, roster: &mesh::Roster, name: &str) -> Vec<mesh::EndpointAddr> {
    let mut names: Vec<&str> = Vec::new();
    if let Some(builder) = &config.builder {
        names.extend(builder.hosts.iter().map(String::as_str));
    }
    if let Some(object) = &config.object {
        names.extend(object.hosts.iter().map(String::as_str));
    }
    let mut sources = Vec::new();
    for host in names {
        if host != name
            && let Some(addr) = roster.addr_of(host)
            && !sources.contains(&addr)
        {
            sources.push(addr);
        }
    }
    sources
}
