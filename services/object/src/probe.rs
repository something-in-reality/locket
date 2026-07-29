//! The holdings probe: which of a set of blobs does another member fully
//! hold? The question the builder's durability wait asks each object host
//! before publishing the Deploy that roots a closure. Read-only on both
//! sides: iroh-blobs' Observe request, one bitfield per blob, completeness
//! judged from the peer's own answer.

use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use futures_util::StreamExt;
use iroh_blobs::Hash;
use iroh_blobs::protocol::ObserveRequest;
use mesh::{Endpoint, endpoint::EndpointAddr};

use crate::{ALPN, Store};

/// How long one whole probe — the dial and every observe — may take. The
/// answers are single bitfields, so a healthy peer sits far inside this
/// whatever the closure's size; a wedged one costs the deadline and reads
/// as unreachable, which the caller retries.
const PROBE: Duration = Duration::from_secs(60);

/// How many of `blobs` the peer does not completely hold. One dial, one
/// observe per blob, [`PROBE`] bounding the lot; a transport failure is the
/// caller's to retry, never read as absence.
pub async fn absent(
    store: &Store,
    endpoint: &Endpoint,
    peer: &EndpointAddr,
    blobs: &[Hash],
) -> Result<usize> {
    let ask = async {
        let connection = endpoint
            .connect(peer.clone(), ALPN)
            .await
            .context("dialing the object host")?;
        let mut absent = 0;
        for blob in blobs {
            let stream = store
                .blobs
                .remote()
                .observe(connection.clone(), ObserveRequest::new(*blob));
            futures_util::pin_mut!(stream);
            let current = stream
                .next()
                .await
                .transpose()
                .with_context(|| format!("observing {blob}"))?;
            if !current.is_some_and(|bitfield| bitfield.is_complete()) {
                absent += 1;
            }
        }
        Ok(absent)
    };
    tokio::time::timeout(PROBE, ask)
        .await
        .map_err(|_| anyhow!("no answer from {} within {PROBE:?}", peer.id))?
}
