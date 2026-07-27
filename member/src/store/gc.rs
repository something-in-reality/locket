//! GC: mark-and-sweep over the fold through the blob store's tag machinery.
//! The mark is a fresh, bounded replay of the closure and deploy topics; a
//! fold that cannot complete — log unreachable, an undecodable fact, a held
//! deploy — aborts the sweep by construction.

use std::collections::{BTreeSet, HashSet};
use std::str::FromStr;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use event_log::Log;
use futures_util::StreamExt;
use iroh_blobs::Hash;
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::store::{ProtectCb, ProtectOutcome};
use palm::converge::protocol::{self, Deploy, PathInfo};
use tracing::{info, warn};

use super::fold;

/// How often a sweep fires. Grace is measured in days; hourly is dense.
pub const INTERVAL: Duration = Duration::from_secs(60 * 60);

/// A rooted ref's persistent tag.
pub fn root_tag(blob: &Hash) -> String {
    format!("root/{blob}")
}

/// Everything a sweep needs, armed once the log role wires up. Until then —
/// and forever on a member never given a log — every sweep aborts: fail-safe.
#[derive(Clone)]
pub struct Sweep {
    pub log: Log,
    pub blobs: FsStore,
    /// The grace window, μs.
    pub grace: u64,
}

pub type Armed = Arc<OnceLock<Sweep>>;

/// The protect callback the blob store's own GC loop calls before each
/// sweep. It runs on the store's private runtime, which has no I/O driver,
/// so the mark is delegated to `runtime` — the daemon's.
pub fn protect(armed: Armed, runtime: tokio::runtime::Handle) -> ProtectCb {
    Arc::new(move |live| {
        let armed = armed.clone();
        let runtime = runtime.clone();
        Box::pin(async move {
            let Some(sweep) = armed.get().cloned() else {
                info!("sweep aborted: no log to fold");
                return ProtectOutcome::Abort;
            };
            match runtime.spawn(mark(sweep)).await {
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

/// The mark: replay both topics to their heads, derive liveness, reconcile
/// the persistent root tags, and return every blob that must survive. The
/// sweep that follows deletes what is neither tagged nor returned here.
pub async fn mark(sweep: Sweep) -> Result<HashSet<Hash>> {
    // The strict fold: unlike the live one, anything unreadable is an error —
    // deleting on a partial state is the one unrecoverable move.
    let mut state = fold::State::default();
    for event in sweep.log.replay_checked(protocol::CLOSURE).await? {
        if event.is::<PathInfo>() {
            state.fact(event.decode()?, event.offset, event.timestamp);
        }
    }
    for event in sweep.log.replay_checked(protocol::DEPLOY).await? {
        if event.is::<Deploy>() {
            state.deploy(event.decode()?, event.offset, event.timestamp);
        }
    }

    // Fact-time against fact-time decides rooting and supersession; the one
    // wall-clock read asks "has grace elapsed". The determinism boundary is
    // the push — the daemon may read clocks, honestly.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("the clock predates the epoch")?
        .as_micros() as u64;
    let live = state.liveness(sweep.grace, now);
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

    // What this replay may judge: a blob some fact names. Ingest writes its
    // tag before it publishes, so a `root/…` tag on a blob no fact names is
    // a build in flight that this replay is simply too old to see — and
    // deleting it deletes bytes no member can fetch back. An unparsable blob
    // ref names no tag either way.
    let known: HashSet<Hash> = state
        .blobs()
        .filter_map(|blob| Hash::from_str(blob).ok())
        .collect();

    // Reconcile the tags: exactly one `root/…` tag per rooted blob, nothing
    // else the fold can account for. Deleting a superseded ref's tag is its
    // move into the grace window, where `keep` carries it.
    let tags = sweep.blobs.tags();
    let mut have = BTreeSet::new();
    let listing = tags.list().await.context("listing tags")?;
    futures_util::pin_mut!(listing);
    while let Some(tag) = listing.next().await {
        let tag = tag.context("reading a tag")?;
        let ours = tag.name.as_ref() == root_tag(&tag.hash).as_bytes();
        if ours && rooted.contains(&tag.hash) {
            have.insert(tag.hash);
        } else if !ours || known.contains(&tag.hash) {
            tags.delete(tag.name.clone())
                .await
                .with_context(|| format!("deleting tag {}", tag.name))?;
        }
    }
    for blob in rooted.difference(&have) {
        tags.set(root_tag(blob), *blob)
            .await
            .with_context(|| format!("tagging {blob}"))?;
    }
    Ok(keep)
}
