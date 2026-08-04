//! belmont-nixos — the NixOS host daemon: one process owning the mesh
//! endpoint and every task the cluster's facts hand this host. Every boot is
//! the same boot: read the credential systemd hands over, derive the keys,
//! bind the mesh, serve what this host serves, and converge on the deploy
//! facts. The seed never comes here, and nothing derived is ever written to
//! disk.

mod bridge;
mod config;
mod converge;
mod genesis;
mod log;
mod retry;
mod switch;

use std::io::IsTerminal;
use std::path::Path;

use anyhow::{Context, Result, bail};
use config::Config;
use mesh::{EndpointId, Handlers};
use protocol::Credential;
use tokio::signal::unix::{SignalKind, signal};
use tracing::{info, warn};

const USAGE: &str = "usage: belmont-nixos [config.toml] | belmont-nixos switch <toplevel>";

/// The daemon's QUIC socket — fixed so the firewall can name it, from the one
/// copy the module in `nix/` opens (`protocol/machine.json`). The port is the
/// daemon's; mesh binds wherever it is told.
const PORT: u16 = protocol::sockets::MESH_PORT;

/// The seam runtime plugs into when apps land: wasm guests arrive as further
/// entries in this table — `runtime` is a handler source, never the host.
/// Until it lands, the table passes through unchanged.
fn guests(handlers: Handlers) -> Handlers {
    handlers
}

/// One supervised task and the name a failure is reported under.
type Task = (&'static str, tokio::task::JoinHandle<()>);

/// Wait for the first of `tasks` to end, and say what ending means. Every one
/// of them loops forever by construction — the retry lives inside the loop —
/// so a handle that completes at all is a task that died, and a panic tokio
/// caught is the usual way. Failing the process is what makes
/// `Restart=on-failure` mean anything: a dropped handle leaves the unit green
/// with replication, the cache, the index or the builder gone for the
/// process's whole life.
async fn supervise(tasks: Vec<Task>) -> anyhow::Error {
    let mut watching = tokio::task::JoinSet::new();
    for (what, handle) in tasks {
        watching.spawn(async move { (what, handle.await) });
    }
    match watching.join_next().await {
        Some(Ok((what, Ok(())))) => {
            anyhow::anyhow!("the {what} task ended, and it was to run forever")
        }
        Some(Ok((what, Err(e)))) => anyhow::anyhow!("the {what} task died: {e}"),
        Some(Err(e)) => anyhow::anyhow!("a task's own supervisor died: {e}"),
        None => anyhow::anyhow!("the daemon supervises no tasks at all"),
    }
}

fn main() -> Result<()> {
    // Diagnostics to stderr; the sink stamps arrivals, so no emitter clock.
    // Both entries narrate here — under the transient switch unit stderr is
    // the journal, which is exactly where a Failed detail reads back from.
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
    match args.next() {
        // The transient unit's entry: the whole blocking chain — realise,
        // profile, activate — in a process PID 1 owns, so the daemon that
        // asked for it is free to die under the activation.
        Some(verb) if verb == "switch" => match (args.next(), args.next()) {
            (Some(toplevel), None) => switch::apply(Path::new(&toplevel)),
            _ => bail!(USAGE),
        },
        Some(path) if args.next().is_none() => daemon(Config::load(Path::new(&path))?),
        None => daemon(Config::default()),
        Some(_) => bail!(USAGE),
    }
}

/// The daemon: credential, genesis, then the runtime. Genesis runs before
/// the runtime exists — it is process work by nature, and nothing async is
/// alive to starve.
fn daemon(config: Config) -> Result<()> {
    // Boot: the credential resolved once, the keys derived from its root —
    // this startup and every other. The age pair's secret half belongs to
    // `belmont-secrets` beside this daemon (src/bin/); the public half is safe
    // to say out loud, and is what `.secret` files are sealed to for this host
    // to open them.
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

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("building the runtime")?
        .block_on(serve(config, credential))
}

/// Everything the daemon is, from the endpoint out — serve before depend:
/// the endpoint binds, the handlers register, the cache listens, and only
/// then does anything ask for the log. A log outage degrades convergence
/// only; a rebooting host still serves every blob it holds.
async fn serve(config: Config, credential: Credential) -> Result<()> {
    let identity = mesh::endpoint_key(&credential.host_root);
    let recipient = mesh::secret_recipient(&credential.host_root);

    let endpoint = mesh::bind(identity, PORT).await?;
    info!(host = %credential.host, id = %endpoint.id(), age = %recipient, "joined the mesh");

    // Roles are presence in lists, never a flag: this host serves the log
    // exactly when its own derived endpoint appears among the log hosts —
    // the closure's word, because the broker beside this daemon is the
    // closure's doing.
    let at_log_home = config.log_hosts(&credential).contains(&endpoint.id());

    // The addresses, factless until the converge fold writes the first fact
    // through them: the object peers, and the log hosts every dial asks
    // first.
    let (peers_tx, peers_rx) = tokio::sync::watch::channel(object::Peers::default());
    let (log_tx, log_rx) = tokio::sync::watch::channel(Vec::<EndpointId>::new());

    // The one way every task reaches the log: the newest fact's word, the
    // closure's word as the factless fallback, one bounded round per ask.
    let dialer = log::LogDialer {
        endpoint: endpoint.clone(),
        at_home: at_log_home,
        fallback: config.log_hosts(&credential),
        fact: log_rx,
        host: credential.host.clone(),
        root: protocol::HostRoot::new(*credential.host_root.as_bytes()),
    };

    // Every host holds a blob store and serves it. The store stands with
    // no log answering: GC dials at each mark, and a mark that cannot
    // complete aborts that sweep alone.
    let gc_dialer = dialer.clone();
    let store = object::Store::open(
        Path::new(object::STATE),
        object::Policy::new(
            object::dial(move || {
                let dialer = gc_dialer.clone();
                async move { dialer.dial().await }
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

    // Every task that runs beside the foreground one is spawned and
    // supervised: a task that ends is a subsystem gone, and this process
    // must die for the unit to restart it.
    let mut tasks: Vec<Task> = Vec::new();

    // Replication runs on every host; each tick reads the watched peers
    // and pulls exactly when this host is among the object hosts.
    tasks.push((
        "replication",
        tokio::spawn(object::replicate::run(
            store.clone(),
            endpoint.clone(),
            peers_rx.clone(),
        )),
    ));

    // The binary cache: nix substitutes every host through its own daemon;
    // a nar miss reads through the mesh from the object hosts. A bind that
    // fails at boot is fatal — the address is the closure's promise — and a
    // serve that dies later is rebound after the backoff: every deploy's
    // realise reads through here, so the listener owes the same patience as
    // every task.
    let listener = tokio::net::TcpListener::bind(object::cache::ADDR)
        .await
        .with_context(|| format!("binding the binary cache at {}", object::cache::ADDR))?;
    let cache_store = store.clone();
    let cache_endpoint = endpoint.clone();
    let cache = tokio::spawn(async move {
        let mut backoff = retry::Backoff::new();
        let mut bound = Some(listener);
        loop {
            let started = std::time::Instant::now();
            let listener = match bound.take() {
                Some(listener) => Ok(listener),
                None => tokio::net::TcpListener::bind(object::cache::ADDR).await,
            };
            match listener {
                Ok(listener) => {
                    let cache = object::cache::Cache::new(
                        cache_store.clone(),
                        cache_endpoint.clone(),
                        peers_rx.clone(),
                    );
                    if let Err(e) = object::cache::serve(listener, cache).await {
                        warn!(
                            error = format!("{e:#}"),
                            "the binary cache died — rebinding"
                        );
                    }
                }
                Err(e) => warn!(error = %e, "the binary cache cannot bind"),
            }
            tokio::time::sleep(backoff.after(started.elapsed())).await;
        }
    });
    tasks.push(("binary cache", cache));
    info!(addr = %object::cache::ADDR, "serving the binary cache");

    let addresses = converge::Addresses {
        us: endpoint.id(),
        peers: peers_tx,
        log: log_tx,
    };
    let mut term = signal(SignalKind::terminate()).context("installing SIGTERM handler")?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
        result = run_tasks(&dialer, &config, &credential, &store, &addresses, tasks) => result?,
    }
    router.shutdown().await.ok();
    endpoint.close().await;
    Ok(())
}

/// The task loops — every one of them rounds of dial-and-follow with the
/// backoff between, so a log outage is waited out with a slow knock and
/// recovery is a fresh replay. Converge runs in the foreground and every
/// other task is supervised beside it, `tasks` carrying the ones the caller
/// already started; no committed positions exist anywhere, and a restarted
/// daemon re-derives.
async fn run_tasks(
    dialer: &log::LogDialer,
    config: &Config,
    credential: &Credential,
    store: &object::Store,
    addresses: &converge::Addresses,
    mut tasks: Vec<Task>,
) -> Result<()> {
    // The index fold: closure and deploy facts behind the binary cache,
    // forever.
    let index_dialer = dialer.clone();
    let index_store = store.clone();
    let index = tokio::spawn(async move {
        let mut backoff = retry::Backoff::new();
        loop {
            let started = std::time::Instant::now();
            match index_dialer.dial().await {
                Ok(log) => {
                    if let Err(e) = index_store.follow(&log).await {
                        warn!(
                            error = format!("{e:#}"),
                            "the index fold died — re-deriving"
                        );
                    }
                }
                Err(e) => warn!(
                    error = format!("{e:#}"),
                    "the index fold cannot reach the log"
                ),
            }
            tokio::time::sleep(backoff.after(started.elapsed())).await;
        }
    });
    tasks.push(("index fold", index));

    // The builder task, gated by its config section — rendered exactly onto
    // the lock's builder hosts. A failed pass (a broken build, a stalled
    // durability wait) is re-derived from a fresh replay after the backoff:
    // everything already done is skipped by derivation, not memory.
    if let Some(builder_config) = config.builder() {
        info!(repo = %builder_config.repo, "holding the builder task");
        let repo = builder_config.repo.clone();
        let trusted = builder_config.trusted.clone();
        let builder_dialer = dialer.clone();
        let store = store.clone();
        let (cluster, host) = (credential.cluster.clone(), credential.host.clone());
        let builder_task = tokio::spawn(async move {
            let mut backoff = retry::Backoff::new();
            loop {
                let started = std::time::Instant::now();
                if let Err(e) =
                    build_round(&builder_dialer, &store, &cluster, &host, &repo, &trusted).await
                {
                    warn!(
                        error = format!("{e:#}"),
                        "the builder task failed — re-deriving"
                    );
                }
                tokio::time::sleep(backoff.after(started.elapsed())).await;
            }
        });
        tasks.push(("builder", builder_task));
    }

    tokio::select! {
        result = converge::run(dialer, &switch::Systemd, &credential.host, addresses) => result,
        e = supervise(tasks) => Err(e),
    }
}

/// One builder round: two connections of the task's own, the nix edge rebuilt
/// from the closure's word, and the fold until it dies.
async fn build_round(
    dialer: &log::LogDialer,
    store: &object::Store,
    cluster: &str,
    host: &str,
    repo: &str,
    trusted: &[String],
) -> Result<()> {
    let deps = builder::Deps {
        endpoint: dialer.endpoint.clone(),
        store: store.clone(),
        publisher: dialer.dial().await?,
        produce: builder::Nix::new(
            cluster.to_owned(),
            host.to_owned(),
            protocol::HostRoot::new(*dialer.root.as_bytes()),
            repo.to_owned(),
            trusted.to_vec(),
            store.clone(),
        ),
        wait: builder::Wait::default(),
    };
    let log = dialer.dial().await?;
    builder::follow(log, deps).await
}
