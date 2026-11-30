//! The tasks that reconcile on the log's folds: [`converge`] on every host, [`blobs`] beside a
//! blob store, and [`builder`] on a builder; and what they share, the nix daemon's connection and
//! the wait for a record a task appended, and the backoff after a failed reconcile.

mod backoff;
pub(crate) mod blobs;
pub(crate) mod builder;
pub(crate) mod converge;

use std::time::Duration;

use anyhow::{Context as _, Result};
use nix::Daemon;
use tokio::sync::watch;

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
        .with_context(|| format!("connecting to the nix daemon outlasted {DAEMON:?}"))?;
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
        .context("a fold holding the record this process appended")?
        .context("a fold ended")?;
    Ok(())
}
