//! The collector's protected set: what the consumers' records reach.
//!
//! iroh-blobs deletes a blob only by its collector, which marks every tag and temporary tag, a
//! hash sequence's with every blob it lists, then asks [`protect`] for more, then sweeps the
//! rest. A store's tags hold the consumers' records alone ([`crate::kept`]), so [`protect`]
//! returns what the records reach.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, Weak};

use iroh_blobs::Hash;
use iroh_blobs::store::{ProtectCb, ProtectOutcome};
#[cfg(test)]
use tokio::sync::watch;
use tracing::warn;

use crate::error::Result;
use crate::kept;

/// What the collector's protection reads: the store.
#[derive(Debug, Clone)]
pub(crate) struct Protection {
    blobs: iroh_blobs::api::Store,
    /// Each pass, counted.
    #[cfg(test)]
    pub(crate) passes: watch::Sender<u64>,
}

impl Protection {
    /// Returns the protection of `blobs`.
    pub(crate) fn new(blobs: &iroh_blobs::api::Store) -> Protection {
        Protection {
            blobs: blobs.clone(),
            #[cfg(test)]
            passes: watch::Sender::new(0),
        }
    }

    /// Returns what the collector holds beyond its own mark: every blob the records reach.
    async fn protected(self) -> Result<HashSet<Hash>> {
        #[cfg(test)]
        self.passes.send_modify(|passes| *passes += 1);
        let contents = kept::contents(&self.blobs).await?;
        let reached = kept::reach(&self.blobs, &contents).await?;
        Ok(reached.into_iter().collect())
    }
}

/// Returns the collector's protection callback over the protection `slot` holds: every blob
/// [`Protection`] holds, or, with the slot empty or dropped or a protection that fails, no pass.
///
/// The protection runs after the collector's mark, so a consumer that holds content by a
/// temporary tag until its record names it is seen in one or the other. The callback holds the
/// slot weakly: the collector runs on the store's own runtime, which lives until the store's last
/// handle drops, and the protection holds a handle.
pub(crate) fn protect(slot: Weak<Mutex<Option<Protection>>>) -> ProtectCb {
    Arc::new(move |live| {
        let protection = slot.upgrade().and_then(|slot| {
            slot.lock()
                .expect("no thread panics holding the protection")
                .clone()
        });
        let protected = protection.map(|protection| tokio::spawn(protection.protected()));
        Box::pin(async move {
            let Some(protected) = protected else {
                return ProtectOutcome::Abort;
            };
            match protected.await {
                Ok(Ok(protected)) => {
                    live.extend(protected);
                    ProtectOutcome::Continue
                }
                Ok(Err(error)) => {
                    warn!(error = %identity::Report::new(&error), "failed to read what the store keeps");
                    ProtectOutcome::Abort
                }
                Err(_) => ProtectOutcome::Abort,
            }
        })
    })
}
