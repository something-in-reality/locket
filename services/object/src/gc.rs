//! GC: mark-and-sweep over the fold, through the blob store's tag machinery.
//! The mark is a fresh bounded replay; a fold that cannot complete — log
//! unreachable, a corrupt fact, a deploy awaiting its facts — aborts the
//! sweep by construction.

use std::collections::{BTreeSet, HashSet};
use std::str::FromStr;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use belmont_log::Log;
use futures_util::StreamExt;
use iroh_blobs::Hash;
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::store::{ProtectCb, ProtectOutcome};
use tracing::{info, warn};

use crate::index;

/// How often a sweep fires. Grace is measured in days; hourly is dense.
pub const SWEEP: Duration = Duration::from_secs(60 * 60);

/// What a host keeps beyond what the deploy plane roots. Rootedness is the
/// rule every member follows; a window past it is the object service's
/// retention policy, and the only knob the service has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retention {
    Rooted,
    /// An unrooted blob survives this many days past the fact that unrooted
    /// it. Its other expression is `grace-days` in `nix/`, one directory
    /// away.
    GraceDays(u32),
}

impl Retention {
    /// The window in μs — fact time, which the mark compares against fact
    /// time.
    pub(crate) fn window(self) -> u64 {
        match self {
            Retention::Rooted => 0,
            Retention::GraceDays(days) => u64::from(days) * 24 * 60 * 60 * 1_000_000,
        }
    }
}

/// How a store collects: the dial its mark reaches the log by, what this
/// host keeps, and how often it checks.
#[derive(Clone)]
pub struct Policy {
    pub dial: crate::Dial,
    pub retention: Retention,
    pub sweep: Duration,
}

impl Policy {
    /// The cluster's policy, sweeping every [`SWEEP`].
    pub fn new(dial: crate::Dial, retention: Retention) -> Self {
        Self {
            dial,
            retention,
            sweep: SWEEP,
        }
    }
}

/// A rooted ref's persistent tag.
pub fn root_tag(blob: &Hash) -> String {
    format!("root/{blob}")
}

/// The protect callback the blob store's own GC loop calls before each sweep.
/// It runs on the store's private runtime, which has no I/O driver, so the
/// mark is delegated to `runtime` — the daemon's. Each sweep dials the log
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

/// The mark: replay both topics to their heads, read the fold in blob refs,
/// reconcile the persistent root tags against it, and return every blob that
/// must survive. The sweep that follows deletes what is neither tagged nor
/// returned here.
pub(crate) async fn mark(log: &Log, blobs: &FsStore, grace: u64) -> Result<HashSet<Hash>> {
    // A replay of its own, and a strict one: a fact that does not decode
    // fails it, because deleting on a partial state is the one unrecoverable
    // move.
    let index = index::replay(log).await?;
    // Fact-time against fact-time decides rooting and supersession; the one
    // wall-clock read asks "has grace elapsed". The determinism boundary is
    // the publish — the daemon may read clocks, honestly.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("the clock predates the epoch")?
        .as_micros() as u64;
    let marked = read(&index.read().expect("index lock"), grace, now)?;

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
        if ours && marked.rooted.contains(&tag.hash) {
            have.insert(tag.hash);
        } else if !ours || marked.known.contains(&tag.hash) {
            tags.delete(tag.name.clone())
                .await
                .with_context(|| format!("deleting tag {}", tag.name))?;
        }
    }
    for blob in marked.rooted.difference(&have) {
        tags.set(root_tag(blob), *blob)
            .await
            .with_context(|| format!("tagging {blob}"))?;
    }
    Ok(marked.keep)
}

/// The fold's verdict in blob refs.
struct Marked {
    /// Every blob that must survive the sweep.
    keep: HashSet<Hash>,
    /// Those of them the deploy plane roots, which carry a persistent tag.
    rooted: BTreeSet<Hash>,
    /// Every blob some fact names — the only tags this replay may judge.
    /// Ingest writes its tag before it publishes, so a `root/…` tag on a blob
    /// no fact names is a build in flight that this replay is simply too old
    /// to see, and deleting it deletes bytes no member can fetch back. An
    /// unparsable blob ref names no tag either way.
    known: HashSet<Hash>,
}

fn read(state: &index::State, grace: u64, now: u64) -> Result<Marked> {
    let live = state.liveness(grace, now);
    if !live.held.is_empty() {
        let held: Vec<&str> = live.held.iter().map(|h| h.closure.as_str()).collect();
        bail!("{} deploys await facts ({})", held.len(), held.join(", "));
    }
    let blob = |store_hash: &str| -> Result<Hash> {
        let info = state
            .info(store_hash)
            .with_context(|| format!("liveness names `{store_hash}` without a fact"))?;
        Hash::from_str(&info.blob_hash).map_err(|e| anyhow!("blob ref of {store_hash}: {e}"))
    };
    let rooted: BTreeSet<Hash> = live
        .rooted
        .iter()
        .map(|hash| blob(hash))
        .collect::<Result<_>>()?;
    let mut keep: HashSet<Hash> = rooted.iter().copied().collect();
    for hash in live.grace.keys() {
        keep.insert(blob(hash)?);
    }
    Ok(Marked {
        keep,
        rooted,
        known: state
            .blobs()
            .filter_map(|blob| Hash::from_str(blob).ok())
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rule and the policy in the one type: a member's window is no
    /// window at all, and the service's is exactly what the cluster declared.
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
