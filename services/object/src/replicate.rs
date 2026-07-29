//! Replication is the fold: an object host eagerly fetches every live blob
//! it lacks from the other object hosts and tags it persistently. Live is
//! rooted-or-in-grace, not rooted alone, because publication precedes
//! rooting: the builder publishes a closure's facts and waits for every
//! holder before it publishes the Deploy that roots them — a holder that
//! fetched only rooted blobs would wait on the builder waiting on it.
//! Nothing pushes — a host that lacks bytes goes and gets them.

use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use iroh_blobs::Hash;
use mesh::{Endpoint, endpoint::EndpointAddr};
use tracing::{info, warn};

use crate::{ALPN, Peers, Store, gc};

/// How often an object host reconciles its holdings against the fold.
const INTERVAL: Duration = Duration::from_secs(30);

/// The duty loop: reconcile forever. Every member runs it; each tick reads
/// the peers the deploy fold currently derives and pulls exactly when this
/// member is among the object hosts — presence in the newest fact's word,
/// decided per pass, so a host the declaration promotes mid-life starts
/// pulling on its next tick. A failed pass is retried on the next tick —
/// the fold keeps saying what must exist.
pub async fn run(store: Store, endpoint: Endpoint, peers: tokio::sync::watch::Receiver<Peers>) {
    loop {
        tokio::time::sleep(INTERVAL).await;
        let peers = peers.borrow().clone();
        if !peers.hosting() {
            continue;
        }
        if let Err(e) = sync(&store, &endpoint, &peers).await {
            warn!(error = format!("{e:#}"), "replication pass failed");
        }
    }
}

/// One pass: fetch every live blob this store lacks, tagging each arrival.
/// Returns how many blobs arrived. Held deploys resolve on later passes as
/// their facts land — a partial rooted set only defers fetches.
pub async fn sync(store: &Store, endpoint: &Endpoint, peers: &Peers) -> Result<usize> {
    // Fact-time decides liveness; the wall clock enters only to ask "has
    // grace elapsed", the same one honest read GC's mark takes.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("the clock predates the epoch")?
        .as_micros() as u64;
    let wanted: Vec<Hash> = {
        let state = store.index.read().expect("index lock");
        let live = state.liveness(store.grace, now);
        live.rooted
            .iter()
            .chain(live.grace.keys())
            .filter_map(|hash| state.info(hash))
            .map(|info| {
                Hash::from_str(&info.blob_hash)
                    .map_err(|e| anyhow!("blob ref of {}: {e}", info.store_hash))
            })
            .collect::<Result<_>>()?
    };
    let mut fetched = 0;
    for blob in wanted {
        if store.blobs.blobs().has(blob).await? {
            continue;
        }
        let mut outcome = Err(anyhow!("no other object host is known"));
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

/// One pull, bounded by [`crate::FETCH`] whole: a stalled peer costs the
/// deadline, then the next peer or the next tick takes over.
async fn fetch(store: &Store, endpoint: &Endpoint, peer: &EndpointAddr, blob: Hash) -> Result<()> {
    // A sweep runs on its own schedule, and the fs store shields only what it
    // has written since the sweep began: a stalled fetch — a bad relay, a
    // slow peer — writes nothing and loses its partial data. Pin the blob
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
