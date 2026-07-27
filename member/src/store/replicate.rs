//! Replication is the fold: a declared holder eagerly fetches every rooted
//! blob it lacks and tags it persistently. Sources — the builder and the
//! other declared holders — come from the config's roster, never from a
//! fact. Non-holders fetch nothing eagerly; they read through the binary
//! cache instead.

use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use iroh_blobs::Hash;
use tracing::{info, warn};

use super::{Store, gc};
use crate::mesh::{Endpoint, EndpointAddr};

/// How often the holder reconciles its holdings against the fold.
const INTERVAL: Duration = Duration::from_secs(30);

/// The holder's duty loop: reconcile forever. A failed pass is retried on
/// the next tick — the fold keeps saying what must exist.
pub async fn run(store: Store, endpoint: Endpoint, sources: Vec<EndpointAddr>) {
    loop {
        tokio::time::sleep(INTERVAL).await;
        if let Err(e) = sync(&store, &endpoint, &sources).await {
            warn!(error = format!("{e:#}"), "replication pass failed");
        }
    }
}

/// One pass: fetch every rooted blob this store lacks, tagging each arrival
/// as rooted. Returns how many blobs arrived. Held deploys resolve on later
/// passes as their facts land — a partial rooted set only defers fetches.
pub async fn sync(store: &Store, endpoint: &Endpoint, sources: &[EndpointAddr]) -> Result<usize> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("the clock predates the epoch")?
        .as_micros() as u64;
    let wanted: Vec<Hash> = {
        let state = store.index.read().expect("index lock");
        // Grace never gates a fetch — only the rooted set is read — so the
        // clock is immaterial here; liveness just wants one.
        let live = state.liveness(0, now);
        live.rooted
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
        let mut outcome = Err(anyhow!("no source configured"));
        for source in sources {
            outcome = fetch(store, endpoint, source, blob).await;
            if outcome.is_ok() {
                break;
            }
        }
        match outcome {
            Ok(()) => {
                fetched += 1;
                info!(blob = %blob, "replicated");
            }
            Err(e) => warn!(blob = %blob, error = format!("{e:#}"), "no source served the blob"),
        }
    }
    Ok(fetched)
}

async fn fetch(
    store: &Store,
    endpoint: &Endpoint,
    source: &EndpointAddr,
    blob: Hash,
) -> Result<()> {
    // A sweep runs on its own schedule, and the fs store shields only what it
    // has written since the sweep began: a stalled fetch — a bad relay, a
    // slow holder — writes nothing and loses its partial data. Pin the blob
    // until the persistent tag below takes over.
    let _pinned = store
        .blobs
        .tags()
        .temp_tag(blob)
        .await
        .context("pinning the blob for the fetch")?;
    let connection = endpoint
        .connect(source.clone(), iroh_blobs::ALPN)
        .await
        .context("dialing the source")?;
    store
        .blobs
        .remote()
        .fetch(connection, blob)
        .await
        .context("fetching over the mesh")?;
    // A holder's copy is a rooted ref the moment it lands: persist the tag
    // now rather than wait for the next sweep's reconcile.
    store
        .blobs
        .tags()
        .set(gc::root_tag(&blob), blob)
        .await
        .context("tagging the replica")?;
    Ok(())
}
