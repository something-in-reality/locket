//! Replication is the fold: an object host eagerly fetches every live blob
//! it lacks from the other object hosts and tags it persistently. Live is
//! rooted-or-in-grace, not rooted alone, because publication precedes
//! rooting: the builder publishes a closure's path info and waits for every
//! replica before it publishes the Deploy that roots them, and a replica that
//! fetched only rooted blobs would wait on the builder waiting on it.
//! Nothing pushes. A host that lacks bytes goes and gets them.

use std::time::{Duration, Instant};

use iroh_blobs::api::Error as BlobsError;

use crate::error::{Error, Result};
use belmont_log::Published;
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
/// is presence in the newest Deploy's list, decided per pass, so a host the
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
            warn!(
                error = &e as &dyn std::error::Error,
                "replication pass failed"
            );
        }
    }
}

/// Fetches every live blob this store lacks, tagging each arrival, and
/// returns how many arrived.
///
/// The reader that tolerates a mark short of its fixpoint: a closure the walk
/// could not finish defers the fetches below it to the pass after its path info
/// lands, and nothing here deletes a byte. Bounded by [`PASS`], and the peers are
/// read from the watch at every blob rather than snapshotted: a pass long
/// enough to matter is a pass long enough for the cluster to have moved, and
/// dialing an endpoint that left it, or pulling after this host's own
/// demotion, is work nothing asked for.
///
/// # Panics
///
/// Panics if the index lock was poisoned by a panicking fold handler.
///
/// # Errors
///
/// [`Error::Blobs`] when the store does not answer, and
/// [`Error::Peers`] when the topology names no other
/// object host.
pub async fn sync(
    store: &Store,
    endpoint: &Endpoint,
    peers: &tokio::sync::watch::Receiver<Peers>,
) -> Result<usize> {
    // Publication time decides liveness; the wall clock enters only to ask "has
    // grace elapsed", the same one honest read GC's mark takes.
    let now = Published::now()?;
    let wanted: Vec<Hash> = {
        let state = store.index.read().expect("index lock");
        let live = state.reached(store.grace, now);
        live.rooted
            .iter()
            .chain(live.grace.keys())
            .filter_map(|hash| state.blob(hash))
            .collect()
    };
    let started = Instant::now();
    let mut fetched = 0;
    for blob in wanted {
        if started.elapsed() > PASS {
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
        if store
            .blobs
            .blobs()
            .has(blob)
            .await
            .map_err(BlobsError::from)?
        {
            continue;
        }
        let mut outcome = Err(Error::Peers);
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
            Err(e) => {
                warn!(blob = %blob, error = &e as &dyn std::error::Error, "no peer served the blob");
            }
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
        .map_err(BlobsError::from)?;
    let pull = async {
        let connection = endpoint
            .connect(peer.clone(), ALPN)
            .await
            .map_err(Error::peer(peer.id))?;
        store
            .blobs
            .remote()
            .fetch(connection, blob)
            .await
            .map_err(Error::peer(peer.id))
    };
    tokio::time::timeout(crate::FETCH, pull)
        .await
        .map_err(Error::peer(peer.id))??;
    // An object host's copy is a rooted ref the moment it lands: persist the
    // tag now rather than wait for the next sweep's reconcile.
    store.blobs.tags().set(gc::root_tag(&blob), blob).await?;
    Ok(())
}
