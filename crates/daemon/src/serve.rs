//! [`serve`]: a host's process on any [`Platform`]: its protocol handlers and tasks; and
//! [`filter`], the events it logs.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::Ipv6Addr;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use identity::{Credential, EndpointId};
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use log::Log;
use object::Store;
use protocol::admission::{self, Admission};
use protocol::process::Process;
use protocol::{Folds, Relay, Role};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

use crate::install::Installer;
use crate::platform::{Bound, Platform};
use crate::relay;
use crate::seat::Seat;
use crate::secrets;
use crate::tasks::backoff::Backoff;
use crate::tasks::progress::Appender;
use crate::tasks::{apps, blobs, builder, converge, jobs};

/// The directory of ssh's server in the state directory.
pub(crate) const SSH: &str = "ssh";

/// The directory of the gateway's certificates and ACME account in the state directory.
const GATEWAY: &str = "gateway";

/// The events the process logs, and on NixOS forwards to the `diagnostic` topic, unless
/// `RUST_LOG` names others: those at `info` and above, of QUIC's state machine and iroh's router
/// their errors alone, and of iroh's connection pool its warnings alone. The first warns of each
/// path it gives up on, which every client that leaves without closing its connection causes,
/// the second of each connection no protocol took, which any endpoint that reaches the host's
/// port causes, and the third informs of each connection it hands out to a fetch. A protocol's
/// handler logs what its own connection did wrong.
#[cfg_attr(
    not(feature = "test-utils"),
    expect(unreachable_pub, reason = "exported under `test-utils`")
)]
pub const EVENTS: &str =
    "info,noq_proto=error,iroh::protocol=error,iroh_util::connection_pool=warn";

/// Returns the filter of the events the process logs: `RUST_LOG`, or without it [`EVENTS`].
pub(crate) fn filter() -> EnvFilter {
    EnvFilter::new(std::env::var("RUST_LOG").unwrap_or_else(|_| EVENTS.to_owned()))
}

/// Runs the host `credential` names on `platform` until its service manager stops the process
/// ([`Platform::stop`]), a task fails or panics, or the host hands the log over, then ends every
/// task, stops the seat, and shuts the router down, which closes the blob store; each stops when
/// the one before it fails to.
///
/// The process reads `config`, what its system states of the host ([`Process`]), binds the
/// host's endpoint on the relay its credential holds, or n0's ([`Platform::bind`]), with its
/// [`Admission`] as the hook, serves on one router admission, ssh,
/// whose sshd reads the files it writes below `ssh` in the platform's state directory and logs in
/// the host's users, the origin of the host's apps ([`gateway::Origin`]), each app of its
/// configuration loaded at its domain ([`apps::load`]), and its listeners
/// ([`gateway::Listeners`]), each to a host of the locket alone, and the blob store when its
/// roles name it, or, on any other host, while it runs an app with inputs. Given its configuration's `gateway`, it binds each TCP port the gateway serves
/// and serves [`gateway::Gateway`] there, its certificates cached below `gateway` in the state
/// directory. On a store host it takes the
/// log's [`Seat`], opening the log's sealed seed where its configuration carries it: with it, it
/// leads the log, binding the log's endpoint under the seed's key on any port, with the same
/// hook, and serving admission and the log there; follows it into its own store, folding that
/// store, until the leader ends it, then leads it; or neither; without it, it keeps a copy of the
/// log in its own store, following the log without end. A leader hands the log over once the host the
/// newest `Declaration` names for it runs its system, and the process then ends, so its service
/// manager starts it again. Given `secrets`, as on a Mac, it opens the host's secrets below that
/// link ([`secrets::open`]); a NixOS host's `locket-secrets.service` opens them instead. It
/// tells its service manager it is ready, then folds the `declaration`, `deploy` and `status`
/// topics, waiting for the log without bound, hands the folds to its admission, and runs the
/// platform's diagnostics and converge, on a host with a blob store the task that keeps its tags,
/// on a builder the builder and its jobs, and a runner of each app with inputs ([`apps::Runner`]),
/// each a task of one set; it records the apps it runs and which failed to load
/// ([`apps::record`]) beside them.
///
/// # Errors
///
/// `config` failing to read, the endpoint or the gateway's ports failing to bind, a route's
/// domain or host refused, the apps' runtime failing to start, a store or ssh's files failing to
/// open, a secret failing to open, and a task failing.
#[cfg_attr(
    not(feature = "test-utils"),
    expect(unreachable_pub, reason = "exported under `test-utils`")
)]
pub async fn serve(
    platform: impl Platform,
    credential: Credential,
    config: &Path,
    secrets: Option<&Path>,
) -> Result<()> {
    let process: Process = fs_err::read_to_string(config)?.parse().with_context(|| {
        format!(
            "failed to read the process configuration `{}`",
            config.display()
        )
    })?;
    let platform = Arc::new(platform);
    let state = platform.state().to_owned();
    let host = credential.seed().id();
    let admission = Admission::new(credential.locket());

    let relay = Relay::from(credential.relay().cloned());
    let key = credential.seed().endpoint_key();
    let hooks = admission.clone();
    let endpoint = platform
        .bind(Bound::Host, relay, move |builder| {
            builder.secret_key(key.clone()).hooks(hooks.clone())
        })
        .await
        .context("failed to bind the host endpoint")?;
    let mut router = Router::builder(endpoint.clone()).accept(admission::ALPN, admission.clone());

    let seed = process.log.as_ref().map(|sealed| {
        let opened = credential.seed().open_log(sealed);
        opened.context("failed to open the log's seed")
    });
    let seed = seed.transpose()?;
    let seat = if seed.is_some() || process.roles.contains(&Role::Object) {
        let relay = Relay::from(credential.relay().cloned());
        let log = credential.log();
        let machine = match seed {
            Some(_) => platform.machine().await?,
            None => None,
        };
        let held = (seed, machine.as_deref());
        Some(Seat::open(&state, log, held, &endpoint, &admission, relay).await?)
    } else {
        None
    };
    let log = seat.as_ref().map_or_else(
        || Log::new(endpoint.clone(), credential.log()),
        |seat| seat.client(&endpoint),
    );
    let (leads, leading) = watch::channel(seat.as_ref().is_some_and(Seat::leads));

    let store = if process.roles.contains(&Role::Object) || process.roles.contains(&Role::Builder) {
        let bucket = process
            .bucket
            .as_ref()
            .map(object::Bucket::open)
            .transpose();
        let bucket = bucket.context("failed to open the bucket")?;
        let store = Store::open(state.join("blobs"), &endpoint, bucket).await?;
        router = router.accept(object::ALPN, store.clone());
        Some(store)
    } else {
        None
    };

    let keys = ssh::Keys::from(credential.seed());
    let ssh = ssh::Server::new(state.join(SSH), &keys, &process.users)
        .context("failed to write the sshd files")?;
    router = router.accept(
        ssh::ALPN,
        Ssh {
            server: ssh,
            admission: admission.clone(),
        },
    );

    router = platform.journal(router);

    let host_of = |admission: &Admission| {
        let admission = admission.clone();
        move |endpoint: &EndpointId| admission.host(endpoint).is_some()
    };
    let loaded = if process.apps.is_empty() {
        apps::Loaded::default()
    } else {
        let engine = app::Apps::new().context("failed to start the apps' runtime")?;
        apps::load(&engine, &process.apps)
    };
    let apps::Loaded {
        domains,
        handlers,
        load,
    } = loaded;
    let blobs = match &store {
        Some(store) => Some(store.clone()),
        None if !handlers.is_empty() => {
            let blobs = Store::open(state.join("blobs"), &endpoint, None).await?;
            router = router.accept(object::ALPN, blobs.clone());
            Some(blobs)
        }
        None => None,
    };
    let origin = gateway::Origin::new(domains, host_of(&admission));
    router = router.accept(gateway::ALPN, origin.clone());
    let listeners = gateway::Listeners::new(process.listeners.clone(), host_of(&admission));
    router = router.accept(gateway::TCP_ALPN, listeners);
    let gateway = match &process.gateway {
        Some(served) => {
            let cache = state.join(GATEWAY);
            let gateway = gateway::Gateway::new(endpoint.clone(), served, origin, cache)?;
            let mut bound = BTreeMap::new();
            for port in gateway.ports() {
                let socket = TcpListener::bind((Ipv6Addr::UNSPECIFIED, port)).await;
                let socket = socket.with_context(|| format!("failed to bind TCP port {port}"))?;
                bound.insert(port, socket);
            }
            Some((gateway, bound))
        }
        None => None,
    };

    let router = router.spawn();
    info!(id = %endpoint.id(), roles = ?process.roles, "serving");
    let stop = platform.stop()?;
    let first = platform.backoff();
    let socket = platform.store().to_owned();
    let mut tasks: JoinSet<Result<Infallible>> = JoinSet::new();
    let running = async {
        if let Some(link) = secrets {
            secrets::open(&process.secrets, credential.seed(), link)?;
        }
        let reloads = platform.reloads()?;
        platform.ready()?;

        let folds = Folds::fold(&log.timeout(None)).await?;
        admission.set_folds(folds.clone());
        let installer = Installer::new(endpoint.clone(), store.clone(), &socket);
        let progress = Appender::spawn(&log);

        platform.diagnostics(&mut tasks, &log, &folds);
        let converge = converge::Converge::new(
            host,
            &log,
            progress.clone(),
            installer.clone(),
            Arc::clone(&platform),
            leading,
        );
        tasks.spawn(converge.run(folds.clone(), reloads, Backoff::new(first)));
        if let Some(path) = platform.credential() {
            let held = Credential::try_from(credential.to_bytes().as_slice())?;
            let path = path.to_owned();
            let folds = folds.clone();
            tasks.spawn(async move { relay::follow(folds, held, &path).await });
        }
        if let Some((gateway, bound)) = gateway {
            tasks.spawn(async move { match gateway.serve(bound).await {} });
        }
        if let Some(store) = &store {
            let tags = blobs::Tags::new(store.clone(), host);
            tasks.spawn(tags.run(folds.clone(), Backoff::new(first)));
        }
        let writer = log.clone();
        tokio::spawn(async move {
            if let Err(error) = apps::record(&writer, host, &load).await {
                warn!(error = %format_args!("{error:#}"), "failed to record the apps' load");
            }
        });
        if let Some(blobs) = &blobs {
            for app in handlers {
                let runner =
                    apps::Runner::new(app, &log, blobs.clone(), folds.clone(), host, first);
                tasks.spawn(runner.await?.run());
            }
        }
        if let Some(store) = &store
            && process.roles.contains(&Role::Object)
        {
            let keeper = apps::Keeper::new(store.clone(), &log, folds.clone(), first).await?;
            tasks.spawn(keeper.run());
        }
        if let Some(store) = &store
            && process.roles.contains(&Role::Builder)
        {
            let builder = builder::Builder::new(
                host,
                &state,
                store.clone(),
                &log,
                progress,
                installer.clone(),
            )?;
            tasks.spawn(builder.run(folds.clone(), Backoff::new(first)));
            let jobs =
                jobs::Jobs::new(host, &state, store.clone(), &log, installer.clone()).await?;
            tasks.spawn(jobs.run(folds.clone(), Backoff::new(first)));
        }
        let seated = async {
            let Some(seat) = &seat else {
                return std::future::pending().await;
            };
            let running = seat.run(&*platform, folds, host, &leads);
            tokio::select! {
                ran = running => ran,
                () = seat.closed() => bail!("log store stopped writing"),
            }
        };
        tokio::select! {
            joined = tasks.join_next() => match joined.context("no task running")? {
                Ok(ended) => ended.map(|never| match never {}),
                Err(panicked) => Err(panicked.into()),
            },
            seated = seated => seated,
        }
    };
    let result = tokio::select! {
        () = stop => Ok(()),
        ended = running => ended,
    };
    // Every task ends before the seat and the router stop, so none is inside the blob store as
    // the router closes it.
    tasks.shutdown().await;
    let seat = match &seat {
        Some(seat) => seat.shutdown().await,
        None => Ok(()),
    };
    let router = router.shutdown().await.context("failed to stop the router");
    // The first error is the process's; each failure to stop after it is logged.
    [seat, router]
        .into_iter()
        .fold(result, |result, stopped| match (result, stopped) {
            (Err(error), Err(stopping)) => {
                warn!(error = %format_args!("{stopping:#}"), "failed to stop");
                Err(error)
            }
            (result, stopped) => result.and(stopped),
        })
}

/// The host's ssh server, logging which endpoint each connection is from: sshd reads its
/// connection from a pipe, so its own log names no peer.
#[derive(Debug, Clone)]
struct Ssh {
    server: ssh::Server,
    admission: Admission,
}

impl ProtocolHandler for Ssh {
    /// Logs the connection's host, or its endpoint for a signed process, and serves it.
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let remote = connection.remote_id();
        match self.admission.host(&remote) {
            Some(host) => info!(%host, "ssh"),
            None => info!(%remote, "ssh from a signed process"),
        }
        self.server.accept(connection).await
    }
}
