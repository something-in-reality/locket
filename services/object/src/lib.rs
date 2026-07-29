//! The object service — closures by hash: a blob store every member serves on
//! the mesh, an index folded from the closure and deploy topics, the binary
//! cache nix substitutes through, the pull an object host owes, and GC over
//! the fold.
//!
//! A library the daemon composes. Nothing here dials a name it was not
//! handed: the transport is an argument, the provider half is a handler the
//! daemon routes on [`ALPN`], and the other object hosts arrive as [`Peers`].

pub mod cache;
mod gc;
pub mod index;
pub mod ingest;
mod peers;
pub mod probe;
pub mod replicate;

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result};
use belmont_log::Log;
use iroh_blobs::store::GcConfig;
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::store::fs::options::Options;
use iroh_blobs::{BlobsProtocol, Hash};

pub use gc::{Policy, Retention, SWEEP, root_tag};
pub use index::Index;
pub use iroh_blobs::ALPN;
pub use peers::Peers;

/// The blob store's home. Its other expression is the `belmont.persist` entry
/// in `nix/`, one directory away — the whole of the mechanism that keeps the
/// two from drifting.
pub const STATE: &str = "/var/lib/belmont-object";

/// One member's holdings: the blobs it has and the index it folded them
/// against. Cloning shares both.
#[derive(Clone)]
pub struct Store {
    pub blobs: FsStore,
    pub index: Index,
    log: Log,
    /// The retention window, μs — zero under [`Retention::Rooted`].
    grace: u64,
}

impl Store {
    /// Open the store at `dir` under `policy`. GC is live from the first
    /// sweep: the mark folds the policy's log, and a fold that cannot
    /// complete aborts the sweep rather than deleting on a partial state.
    pub async fn open(dir: &Path, policy: Policy) -> Result<Self> {
        // The protect callback has to exist before the store it protects, so
        // the store reaches itself through a cell filled the instant `load`
        // returns. A sweep that somehow fires before that aborts.
        let opened: Arc<OnceLock<FsStore>> = Arc::default();
        let grace = policy.retention.window();
        let mut options = Options::new(dir);
        options.gc = Some(GcConfig {
            interval: policy.sweep,
            add_protected: Some(gc::protect(
                policy.log.clone(),
                opened.clone(),
                grace,
                tokio::runtime::Handle::current(),
            )),
        });
        let blobs = FsStore::load_with_opts(dir.join("blobs.db"), options)
            .await
            .with_context(|| format!("opening the blob store at {}", dir.display()))?;
        let _ = opened.set(blobs.clone());
        Ok(Self {
            blobs,
            index: Index::default(),
            log: policy.log,
            grace,
        })
    }

    /// The provider half, for the daemon's handler table: a member serves
    /// whatever blobs it holds, to anyone who asks.
    pub fn protocol(&self) -> BlobsProtocol {
        BlobsProtocol::new(&self.blobs, None)
    }

    /// Fold the closure and deploy topics into the index from offset zero,
    /// then keep folding, forever. `log` is this read's own handle: one
    /// connection serialises every exchange on it.
    pub async fn follow(&self, log: &Log) -> Result<()> {
        index::follow(log, self.index.clone()).await
    }

    /// The mark, run on demand: a replay of its own, the liveness derived
    /// from it, and the root tags reconciled against it. Every blob named
    /// here must survive the sweep.
    pub async fn mark(&self) -> Result<HashSet<Hash>> {
        gc::mark(&self.log, &self.blobs, self.grace).await
    }
}
