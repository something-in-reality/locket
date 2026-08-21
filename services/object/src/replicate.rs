//! Replication is the fold: an object host eagerly fetches every live blob
//! it lacks from the other object hosts and tags it persistently. Live is
//! rooted-or-in-grace, not rooted alone, because publication precedes
//! rooting: the builder publishes a closure's facts and waits for every
//! replica before it publishes the Deploy that roots them, and a replica that
//! fetched only rooted blobs would wait on the builder waiting on it.
//! Nothing pushes. A host that lacks bytes goes and gets them.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use iroh_blobs::Hash;
use mesh::{Endpoint, EndpointAddr};
use tracing::{info, warn};

use crate::{ALPN, Peers, Store, gc};

/// How often an object host reconciles its blob set against the fold.
///
/// Also what the builder's durability wait paces itself by: replicas pull on
/// this tick, so asking faster than once past it only heats the wire.
pub const INTERVAL: Duration = Duration::from_secs(30);

/// How long one pass may run before it stops and lets the next tick derive
/// afresh.
///
/// Fetches are serial and each may cost [`crate::FETCH`], so a joining host
/// with ten thousand wanted blobs and two unreachable peers computes a pass
/// longer than the cluster will live; a pass that ends is a pass whose peer
/// set, wanted set and role are all read again.
const PASS: Duration = Duration::from_mins(30);

/// Reconciles forever.
///
/// Every host runs it; each tick reads the peers the deploy fold currently
/// derives and pulls exactly when this host is among the object hosts. That
/// is presence in the newest fact's list, decided per pass, so a host the
/// declaration promotes at runtime starts pulling on its next tick. A failed
/// pass is retried on the next tick, because the fold keeps stating what must
/// exist.
pub async fn run(store: Store, endpoint: Endpoint, peers: tokio::sync::watch::Receiver<Peers>) {
    loop {
        tokio::time::sleep(INTERVAL).await;
        if !peers.borrow().hosting() {
            continue;
        }
        if let Err(e) = sync(&store, &endpoint, &peers).await {
            warn!(error = format!("{e:#}"), "replication pass failed");
        }
    }
}

/// Fetches every live blob this store lacks, tagging each arrival, and
/// returns how many arrived.
///
/// Held deploys resolve on later passes as their facts land, so a partial
/// rooted set only defers fetches. Bounded by [`PASS`], and the peers are
/// read from the watch at every blob rather than snapshotted: a pass long
/// enough to matter is a pass long enough for the cluster to have moved, and
/// dialing an endpoint that left it, or pulling after this host's own
/// demotion, is work nothing asked for.
///
/// # Panics
///
/// Panics if the index lock was poisoned by a panicking fold handler.
pub async fn sync(
    store: &Store,
    endpoint: &Endpoint,
    peers: &tokio::sync::watch::Receiver<Peers>,
) -> Result<usize> {
    // Fact-time decides liveness; the wall clock enters only to ask "has
    // grace elapsed", the same one honest read GC's mark takes.
    let now = u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("the clock predates the epoch")?
            .as_micros(),
    )
    .context("the clock is past the microsecond epoch")?;
    let wanted: Vec<Hash> = {
        let state = store.index.read().expect("index lock");
        let live = state.liveness(store.grace, now);
        live.rooted
            .iter()
            .chain(live.grace.keys())
            .filter_map(|hash| state.info(hash))
            // A blob ref that is not a hash names no blob to fetch. It is
            // warned about and skipped, never propagated: one malformed fact
            // would otherwise take the whole wanted set with it and no blob
            // would ever be fetched again. That is a stall only the seed
            // owner could clear, on a topic nobody may purge.
            .filter_map(|info| match crate::index::blob_ref(&info.blob_hash) {
                Ok(hash) => Some(hash),
                Err(e) => {
                    warn!(
                        store_hash = %info.store_hash,
                        error = format!("{e:#}"),
                        "a fact's blob ref names no blob — nothing to fetch for it"
                    );
                    None
                }
            })
            .collect()
    };
    let started = Instant::now();
    let mut fetched = 0;
    for blob in wanted {
        if started.elapsed() > PASS {
            warn!(
                fetched,
                "the replication pass reached {PASS:?} — the next tick continues it"
            );
            break;
        }
        // The role and the peer set as they are now, not as they were when
        // the pass began.
        let peers = peers.borrow().clone();
        if !peers.hosting() {
            info!("this host is no longer an object host — the pass ends here");
            break;
        }
        if store.blobs.blobs().has(blob).await? {
            continue;
        }
        let mut outcome = Err(anyhow!(
            "the topology names no other object host to pull from"
        ));
        for peer in peers.others() {
            outcome = fetch(store, endpoint, peer, blob).await;
            if outcome.is_ok() {
                break;
            }
        }
        match outcome {
            Ok(()) => {
                fetched += 1;
                info!(blob = %blob, "replicated");
            }
            Err(e) => warn!(blob = %blob, error = format!("{e:#}"), "no peer served the blob"),
        }
    }
    Ok(fetched)
}

/// Pulls one blob, bounded by [`crate::FETCH`] whole.
///
/// A stalled peer costs the deadline, then the next peer or the next tick takes
/// over.
async fn fetch(store: &Store, endpoint: &Endpoint, peer: &EndpointAddr, blob: Hash) -> Result<()> {
    // A sweep runs on its own schedule, and the fs store shields only what it
    // has written since the sweep began: a stalled fetch, from a bad relay or
    // a slow peer, writes nothing and loses its partial data. Pin the blob
    // until the persistent tag below takes over.
    let _pinned = store
        .blobs
        .tags()
        .temp_tag(blob)
        .await
        .context("pinning the blob for the fetch")?;
    let pull = async {
        let connection = endpoint
            .connect(peer.clone(), ALPN)
            .await
            .context("dialing the object host")?;
        store
            .blobs
            .remote()
            .fetch(connection, blob)
            .await
            .context("fetching over the mesh")
    };
    tokio::time::timeout(crate::FETCH, pull)
        .await
        .map_err(|_| anyhow!("no {blob} from {} within {:?}", peer.id, crate::FETCH))??;
    // An object host's copy is a rooted ref the moment it lands: persist the
    // tag now rather than wait for the next sweep's reconcile.
    store
        .blobs
        .tags()
        .set(gc::root_tag(&blob), blob)
        .await
        .context("tagging the replica")?;
    Ok(())
}
