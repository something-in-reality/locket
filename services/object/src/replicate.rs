//! Replication is the fold: an object host eagerly fetches every closure the
//! deploys root and it does not already hold, from the other object hosts.
//! A closure is one object — the hash sequence a `Deploy` names — so a pass is
//! one request per closure over one connection per peer, and the crate's own
//! downloader carries the pool, the per-provider failover and the split across
//! peers. Nothing pushes. A host that lacks bytes goes and gets them.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use iroh_blobs::api::Error as BlobsError;

use crate::error::{Error, Result};
use belmont_log::Published;
use iroh_blobs::{Hash, HashAndFormat};
use tracing::{info, warn};

use crate::{Downloader, Peers, Store};

/// How often an object host reconciles its blob set against the fold.
pub const INTERVAL: Duration = Duration::from_secs(30);

/// How long one pass may run before it stops and lets the next tick derive
/// afresh.
///
/// A joining host has every rooted closure to fetch and its peers may be
/// unreachable; a pass that ends is a pass whose peer set, wanted set and role
/// are all read again. It bounds each closure's fetch as well as the pass, so
/// one stalled closure cannot spend the whole of it.
const PASS: Duration = Duration::from_mins(30);

/// Reconciles forever.
///
/// Every host runs it; each tick reads the peers the deploy fold currently
/// derives and pulls exactly when this host is among the object hosts. That
/// is presence in the newest Deploy's list, decided per pass, so a host the
/// declaration promotes at runtime starts pulling on its next tick. A failed
/// pass is retried on the next tick, because the fold keeps stating what must
/// exist.
///
/// The downloader is the task's, not the pass's: its connection pool is what
/// makes a thousand-blob closure one connection per peer, and a pool rebuilt
/// per pass would be one connection per pass instead.
pub async fn run(store: Store, downloader: Downloader, peers: tokio::sync::watch::Receiver<Peers>) {
    loop {
        tokio::time::sleep(INTERVAL).await;
        if !peers.borrow().hosting() {
            continue;
        }
        if let Err(e) = sync(&store, &downloader, &peers).await {
            warn!(
                error = &e as &dyn std::error::Error,
                "replication pass failed"
            );
        }
    }
}

/// Fetches every rooted closure this store does not hold whole, and returns
/// how many arrived.
///
/// The reader that tolerates a mark short of its fixpoint: a closure the walk
/// could not finish is fetched all the same, because what names it is the
/// `Deploy`, not the path infos below it. Nothing here deletes a byte.
///
/// Bounded by the pass window, and the peers are read from the watch at every
/// closure rather than snapshotted: a pass long enough to matter is a pass long
/// enough for the cluster to have moved, and dialing an endpoint that left it,
/// or pulling after this host's own demotion, is work nothing asked for.
///
/// # Panics
///
/// Panics if the index lock was poisoned by a panicking fold handler.
///
/// # Errors
///
/// [`Error::Blobs`] when the store does not answer, and [`Error::Log`] when
/// this host's clock reads before the epoch.
pub async fn sync(
    store: &Store,
    downloader: &Downloader,
    peers: &tokio::sync::watch::Receiver<Peers>,
) -> Result<usize> {
    // Publication time decides liveness; the wall clock enters only to ask "has
    // grace elapsed", the same one honest read GC's mark takes.
    let now = Published::now()?;
    let wanted: BTreeSet<Hash> = store
        .index
        .read()
        .expect("index lock")
        .reached(store.grace, now)
        .rooted;
    let deadline = Instant::now() + PASS;
    let mut fetched = 0;
    for closure in wanted {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            warn!(
                fetched,
                "the replication pass reached {PASS:?}; the next tick continues it"
            );
            break;
        }
        // The role and the peer set as they are now, not as they were when
        // the pass began.
        let peers = peers.borrow().clone();
        if !peers.hosting() {
            info!("this host is no longer an object host; the pass ends here");
            break;
        }
        match tokio::time::timeout(left, fetch(store, downloader, peers, closure)).await {
            Ok(Ok(true)) => {
                fetched += 1;
                info!(closure = %closure, "replicated");
            }
            Ok(Ok(false)) => {}
            Ok(Err(e)) => {
                warn!(closure = %closure, error = &e as &dyn std::error::Error, "no peer served the closure");
            }
            Err(elapsed) => {
                warn!(closure = %closure, error = &elapsed as &dyn std::error::Error, "the closure did not arrive inside the pass");
            }
        }
    }
    Ok(fetched)
}

/// Fetches one closure whole, and returns whether anything was missing.
///
/// The one temp tag over the hash sequence protects every member the fetch
/// writes, through the traversal the store's own mark already does: a sweep
/// runs on its own schedule and shields only what has been written since it
/// began, so a member that landed early in a long fetch has nothing else
/// standing behind it until the `Deploy` naming the closure is marked.
async fn fetch(
    store: &Store,
    downloader: &Downloader,
    peers: Peers,
    closure: Hash,
) -> Result<bool> {
    let content = HashAndFormat::hash_seq(closure);
    let _pinned = store
        .blobs
        .tags()
        .temp_tag(content)
        .await
        .map_err(BlobsError::from)?;
    if store
        .blobs
        .remote()
        .local(content)
        .await
        .map_err(BlobsError::other)?
        .is_complete()
    {
        return Ok(false);
    }
    downloader
        .download(content, peers)
        .await
        .map_err(Error::download(closure))?;
    Ok(true)
}
