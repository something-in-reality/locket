//! The tasks that reconcile on the log's folds: on a NixOS host, [`converge`] on every host,
//! [`blobs`] beside a blob store, and [`builder`] on a builder; on a Mac, its own converge
//! ([`crate::darwin`]); and what they share: the [`Folds`] each reconciles on and how a topic is
//! folded ([`fold`]), each task's reconcile ([`backoff::Reconcile`]) and its driver
//! ([`backoff::Backoff::run`]), the nix daemon's connection, a host's `Status` appended when the
//! log is missing it ([`report`]), and the wait for a record a task appended.

pub(crate) mod backoff;
#[cfg(target_os = "linux")]
pub(crate) mod blobs;
#[cfg(target_os = "linux")]
pub(crate) mod builder;
#[cfg(target_os = "linux")]
pub(crate) mod converge;

use std::time::Duration;

use anyhow::{Context as _, Result};
use identity::{Host, Id};
use log::{Log, Payload, Record, Writer};
use nix::{Daemon, System};
use protocol::{Declaration, Declarations, Deploys, Status, Statuses};
use tokio::sync::watch;
use tracing::info;

/// The folds of the `declaration`, `deploy` and `status` topics, as the log's client keeps them.
#[derive(Debug, Clone)]
pub(crate) struct Folds {
    declarations: Declarations,
    deploys: watch::Receiver<Deploys>,
    statuses: watch::Receiver<Statuses>,
}

impl Folds {
    /// Returns the folds of the three topics.
    pub(crate) fn new(
        declarations: Declarations,
        deploys: watch::Receiver<Deploys>,
        statuses: watch::Receiver<Statuses>,
    ) -> Self {
        Folds {
            declarations,
            deploys,
            statuses,
        }
    }

    /// Returns the newest `Declaration`.
    pub(crate) fn declaration(&self) -> Option<Record<Declaration>> {
        self.declarations.borrow().clone()
    }

    /// Returns `decide` of the view of the folds with `declaration` as the newest
    /// `Declaration` ([`protocol::Folds`]).
    pub(crate) fn read<R>(
        &self,
        declaration: &Record<Declaration>,
        decide: impl FnOnce(protocol::Folds<'_>) -> R,
    ) -> R {
        let (deploys, statuses) = (self.deploys.borrow(), self.statuses.borrow());
        decide(protocol::Folds::new(declaration, &deploys, &statuses))
    }

    /// Returns once the newest `Declaration` names `system` for no host (`Declaration::names`),
    /// or the fold ends: an installation or a build of `system` is then work no host waits for.
    pub(crate) async fn undeclared(&self, system: &System) {
        let mut newest = self.declarations.clone();
        let undeclared = newest.wait_for(|newest| {
            let named = newest.as_ref().map(|newest| newest.payload.names(system));
            named != Some(true)
        });
        let _ = undeclared.await;
    }

    /// Returns once a fold changes, or has changed since this value last returned.
    ///
    /// # Errors
    ///
    /// A fold ending.
    async fn changed(&mut self) -> Result<()> {
        tokio::select! {
            changed = self.declarations.changed() => changed,
            changed = self.deploys.changed() => changed,
            changed = self.statuses.changed() => changed,
        }
        .context("log stream ended")
    }
}

/// Folds `T`'s topic with `f` as [`Log::fold`] does, and folds again each time the log fails to
/// answer within its bound, which the log's client logs once at `warn`. The process's tasks start
/// once the log answers; until then it serves admission and exec, and admits no other host.
///
/// # Errors
///
/// The log refusing the subscription.
pub(crate) async fn fold<T, S, F>(log: &Log, f: F) -> Result<watch::Receiver<S>>
where
    T: Payload,
    S: Default + Send + Sync + 'static,
    F: FnMut(&mut S, Record<T>) + Clone + Send + 'static,
{
    loop {
        match log.fold(f.clone()).await {
            Err(error) if error.is_timeout() => {}
            folded => return Ok(folded?),
        }
    }
}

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
        .with_context(|| format!("timed out connecting to the nix daemon after {DAEMON:?}"))?;
    Ok(connected?)
}

/// Appends `status` with `writer`, `host`'s, when the log is missing it
/// ([`protocol::Folds::missing`]), `declaration` being the newest `Declaration`, and returns once
/// the status fold holds it.
///
/// # Errors
///
/// The log refusing or failing to answer the append, and the fold failing to hold it.
pub(crate) async fn report(
    host: Id<Host>,
    writer: &mut Writer<Status>,
    declaration: &Record<Declaration>,
    folds: &mut Folds,
    status: &Status,
) -> Result<()> {
    let missing = folds.read(declaration, |folds| folds.missing(host, status));
    if !missing {
        return Ok(());
    }
    let offset = writer.append(status).await?;
    info!(system = %status.system, result = ?status.result, %offset, "reported");
    let holds = |statuses: &Statuses| {
        let newest = statuses.get(host);
        newest.is_some_and(|newest| newest.offset >= offset)
    };
    folded(&mut folds.statuses, holds).await
}

/// Returns once `fold` holds a record this process appended, which `holds` recognises, so the
/// task's next decision reads it.
///
/// # Errors
///
/// The fold outlasting the log's bound, [`log::ANSWER`], and the fold ending.
async fn folded<S>(fold: &mut watch::Receiver<S>, holds: impl FnMut(&S) -> bool) -> Result<()> {
    tokio::time::timeout(log::ANSWER, fold.wait_for(holds))
        .await
        .context("timed out waiting for the appended record")?
        .context("log stream ended")?;
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use identity::{EndpointId, Format, SecretKey};
    use iroh::address_lookup::memory::MemoryLookup;
    use iroh::endpoint::presets;
    use iroh::protocol::Router;
    use iroh::{Endpoint, RelayMode};
    use log::server::Server;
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
