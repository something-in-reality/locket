//! The tasks that reconcile on the log's folds: on a NixOS host, [`converge`] on every host,
//! [`blobs`] beside a blob store, and [`builder`] on a builder; on a Mac, its own converge
//! ([`crate::darwin`]); and what they share: each task's reconcile on the [`Folds`] ([`backoff::Reconcile`]) and its driver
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
use log::Writer;
use nix::Daemon;
use protocol::fold::Ref;
use protocol::{Folds, Status};
use tracing::info;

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
/// ([`Ref::missing`]), and returns once the status fold holds it.
///
/// # Errors
///
/// The log refusing or failing to answer the append, and the fold failing to hold it.
pub(crate) async fn report(
    host: Id<Host>,
    writer: &mut Writer<Status>,
    folds: &mut Folds,
    status: &Status,
) -> Result<()> {
    let missing = folds.borrow().missing(host, status);
    if !missing {
        return Ok(());
    }
    let offset = writer.append(status).await?;
    info!(system = %status.system, result = ?status.result, %offset, "reported");
    folded(folds, |folds| {
        let newest = folds.statuses().get(host);
        newest.is_some_and(|newest| newest.offset >= offset)
    })
    .await
}

/// Returns once `folds` hold a record this process appended, which `holds` recognises, so the
/// task's next decision reads it.
///
/// # Errors
///
/// The fold outlasting the log's bound, [`log::ANSWER`], and a fold ending.
async fn folded(folds: &mut Folds, holds: impl FnMut(&Ref<'_>) -> bool) -> Result<()> {
    tokio::time::timeout(log::ANSWER, folds.wait_for(holds))
        .await
        .context("timed out waiting for the appended record")?
        .context("log stream ended")?;
    Ok(())
}
