//! The tasks that reconcile on the log's folds: [`converge`] on every host, [`blobs`] beside a
//! blob store, and [`builder`] on a builder; and what they share: the [`Folds`] each reconciles
//! on, each task's reconcile ([`backoff::Reconcile`]) and its driver ([`backoff::Backoff::run`]),
//! the nix daemon's connection, and the wait for a record a task appended.

mod backoff;
pub(crate) mod blobs;
pub(crate) mod builder;
pub(crate) mod converge;

use std::time::Duration;

use anyhow::{Context as _, Result};
use log::Record;
use nix::Daemon;
use protocol::{Declaration, Declarations, Deploys, Statuses};
use tokio::sync::watch;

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
    fn declaration(&self) -> Option<Record<Declaration>> {
        self.declarations.borrow().clone()
    }

    /// Returns `decide` of the view of the folds with `declaration` as the newest
    /// `Declaration` ([`protocol::Folds`]).
    fn read<R>(
        &self,
        declaration: &Record<Declaration>,
        decide: impl FnOnce(protocol::Folds<'_>) -> R,
    ) -> R {
        let (deploys, statuses) = (self.deploys.borrow(), self.statuses.borrow());
        decide(protocol::Folds::new(declaration, &deploys, &statuses))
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

/// The longest the nix daemon takes to accept a connection or answer a query.
const DAEMON: Duration = Duration::from_mins(1);

/// Connects to the nix daemon that holds the host's store.
///
/// # Errors
///
/// The connection failing, and outlasting [`DAEMON`].
async fn daemon() -> Result<Daemon> {
    let connected = tokio::time::timeout(DAEMON, Daemon::connect())
        .await
        .with_context(|| format!("timed out connecting to the nix daemon after {DAEMON:?}"))?;
    Ok(connected?)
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
