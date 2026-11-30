//! [`serve`]: the host process's protocol handlers and tasks, on either platform.

use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use iroh::Endpoint;
use iroh::protocol::Router;
use log::server::Server;
use log::{Log, Payload, Record};
use nix::Daemon;
use object::Store;
use protocol::admission::{self, Admission};
use protocol::process::Process;
use protocol::{Declaration, Deploys, Relay, Role, Statuses};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tracing::info;

use crate::daemon::install::Installer;
use crate::daemon::{blobs, builder, converge, platform, secrets};

/// The longest the nix daemon takes to accept a connection or answer a query.
pub(crate) const DAEMON: Duration = Duration::from_mins(1);

/// Connects to the nix daemon that holds the host's store.
///
/// # Errors
///
/// The connection failing, and outlasting [`DAEMON`].
pub(crate) async fn daemon() -> Result<Daemon> {
    let connected = tokio::time::timeout(DAEMON, Daemon::connect())
        .await
        .with_context(|| format!("connecting to the nix daemon outlasted {DAEMON:?}"))?;
    Ok(connected?)
}

/// Returns once `fold` holds a record this process appended, which `holds` recognises, so the
/// task's next decision reads it.
///
/// # Errors
///
/// The fold outlasting the log's bound, [`log::ANSWER`], and the fold ending.
pub(crate) async fn folded<S>(
    fold: &mut watch::Receiver<S>,
    holds: impl FnMut(&S) -> bool,
) -> Result<()> {
    tokio::time::timeout(log::ANSWER, fold.wait_for(holds))
        .await
        .context("a fold holding the record this process appended")?
        .context("a fold ended")?;
    Ok(())
}

/// Runs the host until its service manager stops the process or a task fails or panics, then
/// shuts the router down, which closes the blob store.
///
/// The process reads its credential and its state directory from the platform, binds the host's
/// endpoint on the relay its credential holds, or n0's, with its [`Admission`] as the hook,
/// serves admission, exec over the shpool sockets below `sessions`, and the log and the blob
/// store when its roles name them, on one router, opens its secrets below the link `secrets`, and
/// tells its service manager it is ready. It then folds the `declaration`, `deploy` and `status`
/// topics ([`fold`]), hands the declaration fold to its admission, and runs the platform's
/// diagnostics and converge, on a host with a blob store the task that keeps its tags, and on a
/// builder the builder, each a task of one set.
pub(crate) async fn serve(config: &Path, secrets: &Path, sessions: PathBuf) -> Result<()> {
    let process: Process = fs_err::read_to_string(config)?.parse().with_context(|| {
        format!(
            "reading {} as the process's configuration",
            config.display()
        )
    })?;
    let credential = platform::credential()?;
    let state = platform::state()?;
    let host = credential.seed().id();
    let admission = Admission::new(credential.cluster());

    let endpoint = Endpoint::builder(Relay::from(credential.relay().cloned()))
        .secret_key(credential.seed().endpoint_key())
        .hooks(admission.clone())
        .bind()
        .await
        .context("binding the host's endpoint")?;
    let mut router = Router::builder(endpoint.clone()).accept(admission::ALPN, admission.clone());

    let server = if process.roles.contains(&Role::Log) {
        let writes = admission.clone();
        let server = Server::open(state.join("log"), move |author, topic| {
            writes.writes(author, topic)
        })?;
        router = router.accept(log::ALPN, server.clone());
        Some(server)
    } else {
        None
    };
    let log = server.as_ref().map_or_else(
        || Log::new(endpoint.clone(), credential.log()),
        |server| server.client(&endpoint),
    );

    let store = if process.roles.contains(&Role::Object) || process.roles.contains(&Role::Builder) {
        let store = Store::open(state.join("blobs"), &endpoint).await?;
        router = router.accept(object::ALPN, store.clone());
        Some(store)
    } else {
        None
    };

    let signed = admission.clone();
    let users = process.users.iter().map(|user| user.as_str().to_owned());
    router = router.accept(
        exec::ALPN,
        exec::server::Server::new(
            move |endpoint| signed.is_signed(endpoint),
            users.collect(),
            sessions,
        ),
    );

    let router = router.spawn();
    info!(id = %endpoint.id(), roles = ?process.roles, "serving");
    let mut terminate = signal(SignalKind::terminate()).context("handling SIGTERM")?;
    let tasks = async {
        secrets::open(&process.files, credential.seed(), secrets)?;
        let hangups = signal(SignalKind::hangup()).context("handling SIGHUP")?;
        platform::ready()?;

        let declarations = fold(&log, Declaration::newest).await?;
        admission.set_declarations(declarations.clone());
        let deploys = fold(&log, Deploys::insert).await?;
        let statuses = fold(&log, Statuses::insert).await?;
        let installer = Installer::new(endpoint.clone(), store.clone());

        let mut tasks: JoinSet<Result<Infallible>> = JoinSet::new();
        let forwarded = platform::diagnostics(&mut tasks, &log, &state, &declarations);
        if let Some(server) = server {
            tasks.spawn(async move {
                server.closed().await;
                bail!("the log's store stopped writing after a failed commit")
            });
        }
        let paths = platform::Paths::default();
        let converge =
            converge::Converge::new(host, &log, installer.clone(), state.clone(), paths)?;
        tasks.spawn(converge.run(
            declarations.clone(),
            deploys.clone(),
            statuses.clone(),
            hangups,
        ));
        if let Some(store) = &store {
            let tags = blobs::Tags::new(store.clone(), host);
            tasks.spawn(tags.run(declarations.clone(), deploys.clone()));
        }
        if let Some(store) = &store
            && process.roles.contains(&Role::Builder)
        {
            let builder = builder::Builder::new(host, &state, store.clone(), &log, forwarded)?;
            tasks.spawn(builder.run(installer.clone(), declarations.clone(), deploys.clone()));
        }
        match tasks.join_next().await.context("the process's tasks")? {
            Ok(ended) => ended,
            Err(panicked) => Err(panicked.into()),
        }
    };
    let result = tokio::select! {
        _ = terminate.recv() => Ok(()),
        ended = tasks => ended.map(|never| match never {}),
    };
    router.shutdown().await.context("stopping the router")?;
    result
}

/// Folds `T`'s topic with `f` as [`Log::fold`] does, and folds again each time the log fails to
/// answer within its bound, which the log's client logs once at `warn`. The process's tasks start
/// once the log answers; until then it serves admission and exec, and admits no other host.
///
/// # Errors
///
/// The log refusing the subscription.
async fn fold<T, S, F>(log: &Log, f: F) -> Result<watch::Receiver<S>>
where
    T: Payload,
    S: Default + Send + Sync + 'static,
    F: FnMut(&mut S, Record<T>) + Clone + Send + 'static,
{
    loop {
        match log.fold(f.clone()).await {
            Err(log::Error::TimedOut { .. }) => {}
            folded => return Ok(folded?),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use identity::{EndpointId, Format, SecretKey};
    use iroh::RelayMode;
    use iroh::address_lookup::memory::MemoryLookup;
    use iroh::endpoint::presets;
    use serde::{Deserialize, Serialize};
    use tracing_subscriber::prelude::*;

    use super::*;

    /// A payload of the test's topic.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct Note(String);

    impl Format for Note {
        const NAME: &'static str = "a note";
    }

    impl Payload for Note {
        const TOPIC: &'static str = "note";
    }

    /// Counts the events at `warn`.
    struct Warnings(Arc<AtomicUsize>);

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Warnings {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if *event.metadata().level() == tracing::Level::WARN {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    /// Binds an endpoint under the key of `seed` on loopback alone, finding others through
    /// `lookup`.
    async fn endpoint(seed: u8, lookup: &MemoryLookup) -> Endpoint {
        Endpoint::builder(presets::Minimal)
            .secret_key(SecretKey::from_bytes(&[seed; 32]))
            .relay_mode(RelayMode::Disabled)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")
            .expect("a loopback address")
            .address_lookup(lookup.clone())
            .bind()
            .await
            .expect("an endpoint")
    }

    // A host whose log is unreachable when its process starts folds again past the log's bound,
    // logs that once, and holds the topic once the log's host serves.
    #[tokio::test]
    async fn fold_outlasts_a_log_that_does_not_answer_and_says_so_once() {
        let warnings = Arc::new(AtomicUsize::new(0));
        let layer = Warnings(Arc::clone(&warnings));
        let _subscriber =
            tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));

        let lookup = MemoryLookup::new();
        let host = endpoint(1, &lookup).await;
        let log = Log::new(
            endpoint(2, &lookup).await,
            host.id().to_string().parse().expect("an id"),
        );
        let mut folding = std::pin::pin!(fold(&log, Vec::<Record<Note>>::push));
        let waited = tokio::time::timeout(Duration::from_secs(35), &mut folding).await;
        assert!(waited.is_err(), "the fold waits for the log past its bound");
        assert_eq!(warnings.load(Ordering::SeqCst), 1);

        let state = tempfile::tempdir().expect("a directory");
        let server = Server::open(state.path(), |_: &EndpointId, _: &str| true).expect("a log");
        let note = Note("held".into());
        let mut writer = server.client(&host).writer();
        writer.append(&note).await.expect("an append");
        lookup.add_endpoint_info(host.addr());
        let router = Router::builder(host).accept(log::ALPN, server).spawn();
        let folded = tokio::time::timeout(Duration::from_secs(35), folding)
            .await
            .expect("the fold resolves once the log serves")
            .expect("the fold");
        assert_eq!(folded.borrow().len(), 1);
        assert_eq!(warnings.load(Ordering::SeqCst), 1);
        router.shutdown().await.expect("the router stops");
    }
}
