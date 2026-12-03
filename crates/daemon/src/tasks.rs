//! The process's tasks on the log's folds: [`converge`] on every host, [`blobs`] beside a blob
//! store, [`builder`] and [`jobs`] on a builder, and [`apps`]' runners and keeper, each a
//! [`Task`](supervisor::Task) its [`Supervisor`](supervisor::Supervisor) runs and restarts; and
//! what they share: the appender of their `Progress` ([`progress::Appender`]), the nix daemon's
//! connection, a host's `Status` appended when the log is missing it ([`report`]), the wait for a
//! record a task appended, and whether a failure is tried again ([`transient`]).

pub(crate) mod apps;
pub(crate) mod blobs;
pub(crate) mod builder;
pub(crate) mod converge;
pub(crate) mod jobs;
pub(crate) mod progress;
pub(crate) mod supervisor;

use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result};
use identity::{Host, Id};
use log::{Batch, Writer};
use nix::Daemon;
use protocol::fold::Ref;
use protocol::{Folds, Status};
use tracing::info;

/// The longest the nix daemon takes to accept a connection or answer a query.
pub(crate) const DAEMON: Duration = Duration::from_mins(1);

/// Connects to the nix daemon that holds the host's store, at `socket`.
///
/// # Errors
///
/// The connection failing, and outlasting [`DAEMON`].
pub(crate) async fn daemon(socket: &Path) -> Result<Daemon> {
    let connected = tokio::time::timeout(DAEMON, Daemon::connect(socket))
        .await
        .with_context(|| format!("timed out connecting to the nix daemon after {DAEMON:?}"))?;
    Ok(connected?)
}

/// Returns whether `error` may succeed if retried as it is, as the outermost cause in its chain
/// that classifies itself says: a [`closure::Error`], [`object::Error`], [`nix::Error`] or
/// [`log::Error`] by its `is_transient`, and a timeout as transient. A failure no cause
/// classifies stands.
pub(crate) fn transient(error: &anyhow::Error) -> bool {
    error
        .chain()
        .find_map(|cause| {
            if let Some(error) = cause.downcast_ref::<closure::Error>() {
                Some(error.is_transient())
            } else if let Some(error) = cause.downcast_ref::<object::Error>() {
                Some(error.is_transient())
            } else if let Some(error) = cause.downcast_ref::<nix::Error>() {
                Some(error.is_transient())
            } else if let Some(error) = cause.downcast_ref::<log::Error>() {
                Some(error.is_transient())
            } else {
                cause.is::<tokio::time::error::Elapsed>().then_some(true)
            }
        })
        .unwrap_or(false)
}

/// Appends `status` with `writer`, `host`'s, when the log is missing it
/// ([`Ref::missing`]), and returns once the status fold holds it.
///
/// # Errors
///
/// The log refusing or failing to answer the append, and the fold failing to hold it.
pub(crate) async fn report(
    host: Id<Host>,
    writer: &Writer,
    folds: &mut Folds,
    status: &Status,
) -> Result<()> {
    let missing = folds.borrow().missing(host, status);
    if !missing {
        return Ok(());
    }
    let offset = writer.commit(Batch::new().put(status)).await?.start;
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

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;

    // The outermost cause that classifies itself decides, through any context; a timeout is
    // transient, and a failure nothing classifies stands.
    #[tokio::test]
    async fn transience_is_the_classified_causes() {
        let lost = nix::Error::Daemon(io::Error::from(io::ErrorKind::ConnectionReset));
        let lost = anyhow::Error::from(closure::Error::Nix(lost)).context("installing");
        assert!(transient(&lost));
        let refused = nix::Error::Refused {
            message: String::from("path is not valid"),
        };
        assert!(!transient(
            &anyhow::Error::from(refused).context("installing")
        ));
        let elapsed = tokio::time::timeout(Duration::ZERO, std::future::pending::<()>())
            .await
            .context("timed out")
            .expect_err("a pending future outlasts no time");
        assert!(transient(&elapsed));
        assert!(!transient(&anyhow::anyhow!("unclassified")));
    }
}
