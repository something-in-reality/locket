//! GC: mark-and-sweep over the fold, through the blob store's own tags. The
//! mark is a fresh bounded replay; a replay that cannot complete aborts the
//! sweep by construction, because deleting on a partial state is the one
//! unrecoverable move. A fact the fold cannot resolve names no blob, so it
//! protects none, and [`read`] warns and marks the rest.

use std::collections::{BTreeSet, HashSet};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use belmont_log::Log;
use futures_util::StreamExt;
use iroh_blobs::Hash;
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::store::{ProtectCb, ProtectOutcome};
use tracing::{info, warn};

use crate::index;

/// How often a sweep fires. Grace is measured in days; hourly is dense.
pub const SWEEP: Duration = Duration::from_hours(1);

/// What a host keeps beyond what the deploy facts root.
///
/// Rootedness is the rule every host follows; a window past it is the object
/// service's retention policy, and the only knob the service has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retention {
    /// A host keeps exactly what the deploy facts root, and nothing else.
    Rooted,
    /// An unrooted blob survives this many days past the fact that unrooted it.
    ///
    /// Its other expression is `grace-days` in `nix/`, one directory away.
    GraceDays(u32),
}

impl Retention {
    /// Returns the window in μs. This is fact time, which the mark compares
    /// against fact time.
    ///
    /// Saturating: the manifest bounds the declaration to ten years, and
    /// saturation keeps the arithmetic total for a lock written by hand, so a
    /// wide window stays wide instead of wrapping to a short one that
    /// collects bytes no host can fetch back.
    pub(crate) fn window(self) -> u64 {
        match self {
            Retention::Rooted => 0,
            Retention::GraceDays(days) => u64::from(days).saturating_mul(24 * 60 * 60 * 1_000_000),
        }
    }
}

/// How a store collects: the dial its mark reaches the log by, what this
/// host keeps, and how often it checks.
///
/// The fields are public because a caller overrides `sweep` through struct
/// update syntax over [`Policy::new`]; the type carries no invariant of its
/// own, which is the reason `C-STRUCT-PRIVATE` asks for.
#[derive(Clone)]
pub struct Policy {
    /// How the mark reaches the log, dialed afresh per sweep.
    pub dial: crate::Dial,
    /// What this host keeps beyond what the deploy facts root.
    pub retention: Retention,
    /// How often a sweep fires.
    pub sweep: Duration,
}

/// Prints the retention and the sweep interval: the dial is a boxed closure,
/// which carries no `Debug`.
impl std::fmt::Debug for Policy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Policy")
            .field("retention", &self.retention)
            .field("sweep", &self.sweep)
            .finish_non_exhaustive()
    }
}

impl Policy {
    /// Returns the cluster's policy, sweeping every [`SWEEP`].
    pub fn new(dial: crate::Dial, retention: Retention) -> Self {
        Self {
            dial,
            retention,
            sweep: SWEEP,
        }
    }
}

/// Returns a rooted ref's persistent tag.
pub fn root_tag(blob: &Hash) -> String {
    format!("root/{blob}")
}

/// Returns the protect callback the blob store's own GC loop calls before
/// each sweep.
///
/// It runs on the store's private runtime, which has no I/O driver, so the
/// mark is delegated to `runtime`, the daemon's. Each sweep dials the log
/// afresh at the moment it marks; a log that does not answer aborts that
/// sweep and costs nothing else.
pub(crate) fn protect(
    dial: crate::Dial,
    blobs: Arc<OnceLock<FsStore>>,
    grace: u64,
    runtime: tokio::runtime::Handle,
) -> ProtectCb {
    Arc::new(move |live| {
        let dial = dial.clone();
        let blobs = blobs.clone();
        let runtime = runtime.clone();
        Box::pin(async move {
            let Some(blobs) = blobs.get().cloned() else {
                info!("sweep aborted: the store is not open yet");
                return ProtectOutcome::Abort;
            };
            match runtime
                .spawn(async move {
                    let log = dial().await.context("dialing the log for the mark")?;
                    mark(&log, &blobs, grace).await
                })
                .await
            {
                Ok(Ok(keep)) => {
                    live.extend(keep);
                    ProtectOutcome::Continue
                }
                Ok(Err(e)) => {
                    warn!(
                        error = format!("{e:#}"),
                        "sweep aborted: the fold could not complete"
                    );
                    ProtectOutcome::Abort
                }
                Err(e) => {
                    warn!(error = %e, "sweep aborted: the mark task died");
                    ProtectOutcome::Abort
                }
            }
        })
    })
}

/// Replays both topics to their heads, reads the fold in blob refs,
/// reconciles the persistent root tags against it, and returns every blob
/// that must survive.
///
/// The sweep that follows deletes what is neither tagged nor returned here.
///
/// # Panics
///
/// Panics if the index lock was poisoned by a panicking fold handler.
pub(crate) async fn mark(log: &Log, blobs: &FsStore, grace: u64) -> Result<HashSet<Hash>> {
    // A replay of its own: a read that failed mid-flight fails it, because
    // deleting on a partial state is unrecoverable.
    let index = index::replay(log).await?;
    // Fact-time against fact-time decides rooting and supersession; the one
    // wall-clock read asks "has grace elapsed". The determinism boundary is
    // the publish, so the daemon may read clocks, honestly.
    let now = u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("the clock predates the epoch")?
            .as_micros(),
    )
    .context("the clock is past the microsecond epoch")?;
    let marks = read(&index.read().expect("index lock"), grace, now);

    // Reconcile the tags: exactly one `root/…` tag per rooted blob, nothing
    // else the fold can account for. Deleting a superseded ref's tag is its
    // move into the grace window, where `keep` carries it.
    let tags = blobs.tags();
    let mut have = BTreeSet::new();
    let listing = tags.list().await.context("listing tags")?;
    futures_util::pin_mut!(listing);
    while let Some(tag) = listing.next().await {
        let tag = tag.context("reading a tag")?;
        let ours = tag.name.as_ref() == root_tag(&tag.hash).as_bytes();
        if ours && marks.rooted.contains(&tag.hash) {
            have.insert(tag.hash);
        } else if !ours || marks.known.contains(&tag.hash) {
            tags.delete(tag.name.clone())
                .await
                .with_context(|| format!("deleting tag {}", tag.name))?;
        }
    }
    for blob in marks.rooted.difference(&have) {
        tags.set(root_tag(blob), *blob)
            .await
            .with_context(|| format!("tagging {blob}"))?;
    }
    Ok(marks.keep)
}

/// What the mark phase concluded, in blob refs.
struct Marks {
    /// Every blob that must survive the sweep.
    keep: HashSet<Hash>,
    /// Those of them the deploy facts root, which carry a persistent tag.
    rooted: BTreeSet<Hash>,
    /// Every blob some fact names: the only tags this replay may judge.
    ///
    /// A `root/…` tag on a blob no fact names belongs to work this replay is
    /// simply too old to see: an ingest whose facts landed after the replay was
    /// taken, or a replica that just arrived. Deleting it deletes bytes no host
    /// can fetch back. An unparsable blob ref names no tag either way.
    known: HashSet<Hash>,
}

/// Returns what the mark phase concluded, read tolerantly.
///
/// A deploy still awaiting its facts, or a fact whose blob ref is not a hash,
/// is warned about and skipped: it names no blob, so it protects none, and
/// the sweep proceeds on what the log does say. Failing here instead would
/// abort every sweep on every host for as long as the fact stood, and the
/// topics never expire and hosts are denied purge, so only the seed owner
/// could ever clear it.
///
/// Skipping is safe because it withholds no protection: a store hash with no
/// fact is a blob this replay knows nothing about, and [`Marks::known`] is
/// what keeps such a blob's ingest tag alive.
fn read(state: &index::State, grace: u64, now: u64) -> Marks {
    let live = state.liveness(grace, now);
    for held in &live.held {
        warn!(
            endpoint = %held.endpoint,
            system = %held.system,
            missing = held.missing.len(),
            "a deploy awaits facts — the sweep marks what the log names and no more"
        );
    }
    let blob = |store_hash: &str| -> Option<Hash> {
        let info = state.info(store_hash)?;
        match index::blob_ref(&info.blob_hash) {
            Ok(hash) => Some(hash),
            Err(e) => {
                warn!(
                    store_hash,
                    error = format!("{e:#}"),
                    "a fact's blob ref names no blob — nothing of it to keep"
                );
                None
            }
        }
    };
    let rooted: BTreeSet<Hash> = live.rooted.iter().filter_map(|hash| blob(hash)).collect();
    let mut keep: HashSet<Hash> = rooted.iter().copied().collect();
    keep.extend(live.grace.keys().filter_map(|hash| blob(hash)));
    Marks {
        keep,
        rooted,
        known: state
            .blobs()
            .filter_map(|blob| index::blob_ref(blob).ok())
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The rule and the policy in a single type: a host's window is no window at
    // all, and the service's is exactly what the cluster declared.
    #[test]
    fn rootedness_is_a_window_of_zero() {
        assert_eq!(Retention::Rooted.window(), 0);
        assert_eq!(Retention::GraceDays(1).window(), 86_400_000_000);
        assert_eq!(
            Retention::GraceDays(30).window(),
            30 * Retention::GraceDays(1).window()
        );
    }
}
