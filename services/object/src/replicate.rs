//! Replication is the fold: an object host eagerly fetches every rooted blob
//! it lacks from the other object hosts and tags it persistently. Nothing
//! pushes — a host that lacks bytes goes and gets them.

use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use iroh_blobs::Hash;
use mesh::{Endpoint, endpoint::EndpointAddr};
use tracing::{info, warn};

use crate::{ALPN, Peers, Store, gc};

/// How often an object host reconciles its holdings against the fold.
const INTERVAL: Duration = Duration::from_secs(30);

/// The duty loop: reconcile forever. A failed pass is retried on the next
/// tick — the fold keeps saying what must exist.
pub async fn run(store: Store, endpoint: Endpoint, peers: Peers) {
    loop {
        tokio::time::sleep(INTERVAL).await;
        if let Err(e) = sync(&store, &endpoint, &peers).await {
            warn!(error = format!("{e:#}"), "replication pass failed");
        }
    }
}

/// One pass: fetch every rooted blob this store lacks, tagging each arrival
/// as rooted. Returns how many blobs arrived. Held deploys resolve on later
/// passes as their facts land — a partial rooted set only defers fetches.
pub async fn sync(store: &Store, endpoint: &Endpoint, peers: &Peers) -> Result<usize> {
    let wanted: Vec<Hash> = {
        let state = store.index.read().expect("index lock");
        state
            .rooted()
            .iter()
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
    let connection = endpoint
        .connect(peer.clone(), ALPN)
        .await
        .context("dialing the object host")?;
    store
        .blobs
        .remote()
        .fetch(connection, blob)
        .await
        .context("fetching over the mesh")?;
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
