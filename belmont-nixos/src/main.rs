//! belmont-nixos — the NixOS member daemon: one process owning the mesh endpoint
//! and every duty the cluster's facts hand this host. Every boot is the same
//! boot: read the credential systemd hands over, derive the keys, bind the
//! mesh, serve what this host serves, and converge on the deploy facts. The
//! seed never comes here, and nothing derived is ever written to disk.

mod bridge;
mod config;
mod converge;
mod genesis;
mod log;
mod switch;

use std::io::IsTerminal;
use std::path::Path;

use anyhow::{Context, Result, bail};
use config::Config;
use mesh::{EndpointId, Handlers};
use protocol::Credential;
use tokio::signal::unix::{SignalKind, signal};
use tracing::{info, warn};

const USAGE: &str = "usage: belmont-nixos [config.toml]";

/// The daemon's QUIC socket — fixed so the firewall can name it; the module
/// in `nix/`, one directory away, opens exactly this and mDNS. Daemon
/// vocabulary: mesh binds wherever it is told.
const PORT: u16 = 8012;

/// The seam runtime plugs into when apps land: wasm guests arrive as further
/// entries in this table — `runtime` is a handler source, never the host.
/// Until it lands, the table passes through unchanged.
fn guests(handlers: Handlers) -> Handlers {
    handlers
}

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
    let config = match args.next() {
        Some(path) if args.next().is_none() => Config::load(Path::new(&path))?,
        None => Config::default(),
        Some(_) => bail!(USAGE),
    };

    // Boot: the credential resolved once, the keys derived from its root —
    // this startup and every other. The age pair's secret half belongs to
    // the opener beside this daemon (`belmont-secrets`, src/bin/); the public
    // half is safe to say out loud, and is what `.secret` files are sealed
    // to for this host to open them.
    let credential = Credential::from_boot()?;

    // Genesis: a pool carrying this host's first closure is converged from
    // before anything asks for the log — on a log host the broker is inside
    // that closure, so the opens below find it. The same look happens on
    // every boot; a machine that owns a generation finds nothing due.
    if let Some(genesis) = genesis::due() {
        info!(closure = %genesis.toplevel.display(), "genesis: converging from the pool");
        genesis::converge(&genesis)?;
        info!("genesis: the system owns its generation");
    }

    let identity = mesh::endpoint_key(&credential.host_root);
    let recipient = mesh::secret_recipient(&credential.host_root);

    let endpoint = mesh::bind(identity, PORT).await?;
    info!(host = %credential.host, id = %endpoint.id(), age = %recipient, "joined the mesh");

    // Roles are presence in lists, never a flag: this host serves the log
    // exactly when its own derived endpoint appears among the log hosts.
    let log_hosts = config.log_hosts(&credential);
    let at_log_home = log_hosts.contains(&endpoint.id());

    // Every member holds a blob store and serves it; GC marks against a log
    // connection dialed per sweep, and a fold that cannot complete aborts
    // the sweep.
    let member = log::Member {
        host: &credential.host,
        root: &credential.host_root,
    };
    let gc_log = log::open(&endpoint, at_log_home, &log_hosts, member).await;
    let store = object::Store::open(
        Path::new(object::STATE),
        object::Policy::new(
            object::dial(move || {
                let log = gc_log.clone();
                async move { Ok(log) }
            }),
            config.retention(),
        ),
    )
    .await?;

    // The handler table: each cluster service only at its home — the foreign
    // protocol adapted where it lives. Everyone else speaks the service's
    // wire across the mesh; no loopback carry remains anywhere.
    let mut handlers = Handlers::new().route(object::ALPN, store.protocol());
    if at_log_home {
        handlers = handlers.route(
            belmont_log::ALPN,
            bridge::Forward::to(belmont_log::LOCAL.parse()?),
        );
        info!(service = "log", addr = %belmont_log::LOCAL, "serving");
    }
    let router = guests(handlers).serve(endpoint.clone())?;

    let mut term = signal(SignalKind::terminate()).context("installing SIGTERM handler")?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
        result = duties(&endpoint, &credential, &config, at_log_home, &log_hosts, &store) => result?,
    }
    router.shutdown().await.ok();
    endpoint.close().await;
    Ok(())
}

/// The duty loops, each on a log connection of its own, and then the converge
/// fold in the foreground. Returns only when the fold dies — no committed
/// positions exist anywhere; a restarted daemon replays and re-derives.
async fn duties(
    endpoint: &mesh::Endpoint,
    credential: &Credential,
    config: &Config,
    at_log_home: bool,
    log_hosts: &[EndpointId],
    store: &object::Store,
) -> Result<()> {
    // The index fold: closure and deploy facts behind the binary cache,
    // forever.
    let member = log::Member {
        host: &credential.host,
        root: &credential.host_root,
    };
    let index_log = log::open(endpoint, at_log_home, log_hosts, member).await;
    let index_store = store.clone();
    tokio::spawn(async move {
        if let Err(e) = index_store.follow(&index_log).await {
            warn!(error = format!("{e:#}"), "the index fold died");
        }
    });

    // The builder duty, gated by its config section — rendered exactly onto
    // the lock's builder hosts. A failed pass (a broken build, a stalled
    // durability wait) is re-derived from a fresh replay on a slow tick:
    // everything already done is skipped by derivation, not memory.
    if let Some(builder_config) = config.builder() {
        info!(repo = %builder_config.repo, "holding the builder duty");
        let repo = builder_config.repo.clone();
        let trusted = builder_config.trusted.clone();
        let endpoint = endpoint.clone();
        let store = store.clone();
        let log_hosts = log_hosts.to_vec();
        let (cluster, host) = (credential.cluster.clone(), credential.host.clone());
        // The task's own copy of the root stays in a zeroizing carrier; the
        // per-retry reconstruction below is transient by construction.
        let root = protocol::HostRoot::new(*credential.host_root.as_bytes());
        tokio::spawn(async move {
            const RETRY: std::time::Duration = std::time::Duration::from_secs(30);
            loop {
                let deps = builder::Deps {
                    endpoint: endpoint.clone(),
                    store: store.clone(),
                    publisher: log::open(
                        &endpoint,
                        at_log_home,
                        &log_hosts,
                        log::Member {
                            host: &host,
                            root: &root,
                        },
                    )
                    .await,
                    produce: builder::Machinery::new(
                        cluster.clone(),
                        host.clone(),
                        protocol::HostRoot::new(*root.as_bytes()),
                        repo.clone(),
                        trusted.clone(),
                        store.clone(),
                    ),
                    wait: builder::Wait::default(),
                };
                let duty_log = log::open(
                    &endpoint,
                    at_log_home,
                    &log_hosts,
                    log::Member {
                        host: &host,
                        root: &root,
                    },
                )
                .await;
                if let Err(e) = builder::follow(duty_log, deps).await {
                    warn!(
                        error = format!("{e:#}"),
                        "the builder duty failed — re-deriving"
                    );
                }
                tokio::time::sleep(RETRY).await;
            }
        });
    }

    // The address book: the newest Deploy naming this host carries the
    // topology its closure was rendered with — read from the fact, held as a
    // value. A topology change arrives as a new closure whose switch restarts
    // this daemon, so the fact is re-read exactly when it can have changed.
    let publisher = log::open(endpoint, at_log_home, log_hosts, member).await;
    let topology = converge::topology(&publisher, &credential.host).await?;
    let peers = match &topology {
        Some(topology) => object::Peers::of(topology, endpoint.id())?,
        None => object::Peers::default(),
    };

    if peers.hosting() {
        info!(others = peers.others().len(), "hosting the object service");
    }
    // The peers as a watched value: replication and the cache read the
    // newest derivation at each pass. An object host — its own presence
    // among the hosts, never a flag — eagerly replicates every rooted blob
    // it lacks; everyone else's replicate tick reads its absence and rests.
    let (peers_tx, peers_rx) = tokio::sync::watch::channel(peers);
    tokio::spawn(object::replicate::run(
        store.clone(),
        endpoint.clone(),
        peers_rx.clone(),
    ));

    // The binary cache: nix substitutes every member through its own daemon;
    // a nar miss reads through the mesh from the object hosts.
    let listener = tokio::net::TcpListener::bind(object::cache::ADDR)
        .await
        .with_context(|| format!("binding the binary cache at {}", object::cache::ADDR))?;
    let cache = object::cache::Cache::new(store.clone(), endpoint.clone(), peers_rx);
    tokio::spawn(async move {
        if let Err(e) = object::cache::serve(listener, cache).await {
            warn!(error = format!("{e:#}"), "the binary cache died");
        }
    });
    info!(addr = %object::cache::ADDR, "serving the binary cache");

    let deploys = log::open(endpoint, at_log_home, log_hosts, member).await;
    let converged = converge::run(&deploys, &publisher, &credential.host).await;
    drop(peers_tx);
    converged
}
