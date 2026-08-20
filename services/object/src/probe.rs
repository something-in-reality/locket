//! The blob-set probe: which of a set of blobs does another host fully
//! hold? The question the builder's durability wait asks each object host
//! before publishing the Deploy that roots a closure. Read-only on both
//! sides: iroh-blobs' Observe request, one bitfield per blob, completeness
//! judged from the peer's own answer.

use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use futures_util::StreamExt;
use iroh_blobs::Hash;
use iroh_blobs::protocol::ObserveRequest;
use mesh::{Endpoint, EndpointAddr};

use crate::{ALPN, Store};

/// How long the dial and the first answer may take — the fixed part of a
/// probe, before any of the closure is asked about.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// What each blob adds to the budget. The work a probe does is round trips,
/// not bytes, so its cost scales with the closure: a NixOS toplevel is
/// thousands of paths, and a flat bound would time out on every one of them
/// against a healthy replica — which the caller reads as a replica that
/// lacks everything.
const PER_BLOB: Duration = Duration::from_millis(100);

/// How many observes share the one connection. The answers are
/// single bitfields, so a closure's worth of them is a batch of round trips
/// rather than a queue of them.
const CONCURRENCY: usize = 32;

/// Returns how long a probe of `blobs` many may take.
fn budget(blobs: usize) -> Duration {
    CONNECT_TIMEOUT + PER_BLOB * u32::try_from(blobs).unwrap_or(u32::MAX)
}

/// Returns how many of `blobs` the peer does not completely hold.
///
/// One dial, one observe per blob, [`CONCURRENCY`] of them in flight and
/// [`budget`] bounding the lot; a transport failure is the caller's to retry,
/// never read as absence.
pub async fn absent(
    store: &Store,
    endpoint: &Endpoint,
    peer: &EndpointAddr,
    blobs: &[Hash],
) -> Result<usize> {
    let budget = budget(blobs.len());
    let ask = async {
        let connection = endpoint
            .connect(peer.clone(), ALPN)
            .await
            .context("dialing the object host")?;
        // Owned, not borrowed: the build task that calls this hands its whole
        // pass to a boxed future, and a borrow taken across the concurrency
        // here is what trips rustc's higher-ranked `Send` inference there.
        let answers = futures_util::stream::iter(blobs.to_vec())
            .map(|blob| {
                let connection = connection.clone();
                async move {
                    let stream = store
                        .blobs
                        .remote()
                        .observe(connection, ObserveRequest::new(blob));
                    futures_util::pin_mut!(stream);
                    let current = stream
                        .next()
                        .await
                        .transpose()
                        .with_context(|| format!("observing {blob}"))?;
                    Result::<bool>::Ok(!current.is_some_and(|bitfield| bitfield.is_complete()))
                }
            })
            .buffer_unordered(CONCURRENCY);
        futures_util::pin_mut!(answers);
        let mut absent = 0;
        while let Some(lacks) = answers.next().await {
            if lacks? {
                absent += 1;
            }
        }
        Ok(absent)
    };
    tokio::time::timeout(budget, ask)
        .await
        .map_err(|_| anyhow!("no answer from {} within {budget:?}", peer.id))?
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The budget is the work. A NixOS toplevel is one to five thousand
    /// paths, and the flat minute a probe used to carry could not answer for
    /// them at any real round-trip time — which the caller scored as a replica
    /// lacking the whole closure.
    #[test]
    fn the_budget_scales_with_the_closure() {
        assert_eq!(budget(0), CONNECT_TIMEOUT);
        assert!(budget(1500) > Duration::from_mins(2));
        assert!(budget(5000) > Duration::from_mins(8));
        assert!(budget(5000) > budget(1500));
    }
}
