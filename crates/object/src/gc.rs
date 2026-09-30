//! GC: mark-and-sweep over the fold. The mark is a fresh bounded replay and
//! reads only; a replay that cannot complete aborts the sweep by construction,
//! because deleting on a partial state is the one unrecoverable move. A rooting
//! deploy whose closure the log does not describe is that state, and [`read`]
//! refuses it.
//!
//! Nothing is written down: the log describes what must live and the replay
//! starts at offset zero every sweep. The one thing the log does not yet
//! describe is the ingest window, which the blob store's own temp tags hold.

use std::collections::HashSet;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crate::error::{Error, Result};
use belmont_log::{Dial, Log};
use iroh_blobs::Hash;
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::store::{ProtectCb, ProtectOutcome};
use tracing::{info, warn};

use crate::index;

/// How often a sweep fires. Grace is measured in days; hourly is dense.
const SWEEP: Duration = Duration::from_hours(1);

/// What a host keeps beyond what the deploys root.
///
/// Rootedness is the rule every host follows; a window past it is the object
/// service's retention policy, and the only knob the service has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retention {
    /// A host keeps exactly what the deploys root, and nothing else.
    Rooted,
    /// An unrooted blob survives this many days past the record that unrooted
    /// it.
    ///
    /// Its other expression is `grace-days` in `nix/`, one directory away.
    GraceDays(u32),
}

impl Retention {
    /// Returns the window past rootedness, which the mark adds to publication
    /// time.
    ///
    /// Saturating: the manifest bounds the declaration to ten years, and
    /// saturation keeps the arithmetic total for a lock written by hand, so a
    /// wide window stays wide instead of wrapping to a short one that
    /// collects bytes no host can fetch back.
    pub(crate) fn window(self) -> Duration {
        match self {
            Retention::Rooted => Duration::ZERO,
            Retention::GraceDays(days) => {
                Duration::from_secs(u64::from(days).saturating_mul(24 * 60 * 60))
            }
        }
    }
}

/// How a store collects: the way its mark reaches the log, what this host
/// keeps, and how often it checks.
#[derive(Clone, Debug)]
pub struct Policy {
    /// How the mark reaches the log, dialed afresh per sweep.
    pub(crate) dial: Arc<dyn Dial>,
    /// What this host keeps beyond what the deploys root.
    pub(crate) retention: Retention,
    /// How often a sweep fires.
    pub(crate) sweep: Duration,
}

impl Policy {
    /// Returns the cluster's policy, sweeping hourly: grace is measured in
    /// days, so anything denser buys nothing.
    #[must_use]
    pub fn new(dial: Arc<dyn Dial>, retention: Retention) -> Self {
        Self {
            dial,
            retention,
            sweep: SWEEP,
        }
    }

    /// Puts `every` in the hourly sweep's place. The crate's tests sweep on a
    /// pace a test can wait out.
    #[cfg(test)]
    pub(crate) fn sweeping(self, every: Duration) -> Self {
        Self {
            sweep: every,
            ..self
        }
    }
}

/// Returns the protect callback the blob store's own GC loop calls before
/// each sweep.
///
/// It runs on the store's private runtime, which has no I/O driver, so the
/// mark is delegated to `runtime`, the daemon's. Each sweep dials the log
/// afresh at the moment it marks; a log that does not answer aborts that
/// sweep and costs nothing else.
///
/// The hook is documented as additive, and this is an additive use of it: the
/// mark reads the log, extends the live set, and writes nowhere.
pub(crate) fn protect(
    dial: Arc<dyn Dial>,
    opened: Arc<OnceLock<FsStore>>,
    grace: Duration,
    runtime: tokio::runtime::Handle,
) -> ProtectCb {
    Arc::new(move |live| {
        let dial = dial.clone();
        let opened = opened.clone();
        let runtime = runtime.clone();
        Box::pin(async move {
            if opened.get().is_none() {
                info!("sweep aborted: the store is not open yet");
                return ProtectOutcome::Abort;
            }
            match runtime
                .spawn(async move {
                    let log = dial.dial().await.map_err(Error::Dial)?;
                    mark(&log, grace).await
                })
                .await
            {
                Ok(Ok(keep)) => {
                    live.extend(keep);
                    ProtectOutcome::Continue
                }
                Ok(Err(e)) => {
                    warn!(
                        error = &e as &dyn std::error::Error,
                        "sweep aborted: the mark could not complete"
                    );
                    ProtectOutcome::Abort
                }
                Err(e) => {
                    warn!(
                        error = &e as &dyn std::error::Error,
                        "sweep aborted: the mark task died"
                    );
                    ProtectOutcome::Abort
                }
            }
        })
    })
}

/// Replays both topics to their heads and returns every blob that must
/// survive the sweep.
///
/// The sweep that follows deletes whatever is neither returned here nor held by
/// a tag the store keeps itself. A read the fold cannot complete rides out as
/// the refusal, so no sweep ever begins on a partial mark.
pub(crate) async fn mark(log: &Log, grace: Duration) -> Result<HashSet<Hash>> {
    // A replay of its own: a read that failed mid-flight fails it, because
    // deleting on a partial state is unrecoverable.
    let index = index::replay(log).await?;
    // The window is measured against the newest instant the replay observed,
    // so an object host reads no clock of its own: publication time against
    // publication time, the one comparison `Published` exists for. The log's
    // now is a lower bound on the broker's, so a window is long rather than
    // short, and a quiet log holds a superseded closure past its window rather
    // than collecting it early.
    read(&index, grace)
}

/// Returns what the mark phase concluded, or the rooting deploys that left the
/// mark short of its fixpoint.
///
/// The sweep may not begin before the mark reaches a fixpoint: a rooting deploy
/// whose closure the log does not describe leaves store paths the running
/// generation needs outside the rooted set, and under [`Retention::Rooted`]
/// nothing stands behind them. The refusal rides out as an error, [`protect`]
/// turns it into [`ProtectOutcome::Abort`], and the whole sweep is skipped.
///
/// A superseded closure the walk could not finish is warned about instead: no
/// running generation names it, so its cost is the grace window on the store
/// paths the walk never reached.
///
/// A mark that read no deploy at all is the same refusal: the deploys are what
/// root everything this host holds, so a replay that saw none would sweep the
/// whole store. Whether the log knows nothing or says nothing must live is the
/// object cycle's to tell apart.
fn read(index: &index::Index, grace: Duration) -> Result<HashSet<Hash>> {
    if !index.deployed() {
        return Err(Error::record(
            "expected the log to name at least one deploy, found none; a log that holds no \
             deploy reads the same here as one that lost the deploys it held, so nothing is \
             swept; commit a revision to main and let the builder instruct this cluster's \
             hosts",
        ));
    }
    let live = index.liveness(grace).map_err(|rooting| {
        Error::record(format!(
            "expected a path info for every store path a rooting deploy reaches, found {}; \
             publish a newer Deploy for each host named — commit a revision to main and let the \
             builder supersede the one on the log",
            rooting
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ")
        ))
    })?;
    for held in &live.held {
        warn!(
            endpoint = %held.endpoint,
            store_path = %held.store_path,
            missing = held.missing.len(),
            "a superseded closure the log does not describe; its grace window ends here"
        );
    }
    Ok(live.keep)
}

#[cfg(test)]
mod tests {
    use super::*;

    // The rule and the policy in a single type: a host's window is no window at
    // all, and the service's is exactly what the cluster declared.
    #[test]
    fn rootedness_is_a_window_of_zero() {
        assert_eq!(Retention::Rooted.window(), Duration::ZERO);
        assert_eq!(Retention::GraceDays(1).window(), Duration::from_hours(24));
        assert_eq!(
            Retention::GraceDays(30).window(),
            30 * Retention::GraceDays(1).window()
        );
    }
}
