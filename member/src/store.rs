//! The store module: bytes as the member's floor protocol — a blob store
//! every member serves on the mesh, an index folded from closure and deploy
//! facts, the loopback binary cache nix reads through, the holder's
//! replication duty, and GC over the fold.

pub mod cache;
pub mod fold;
pub mod gc;
pub mod ingest;
pub mod replicate;
#[cfg(test)]
mod tests;

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use iroh_blobs::BlobsProtocol;
use iroh_blobs::store::GcConfig;
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::store::fs::options::Options;

pub use iroh_blobs::ALPN;

/// The blob store's home, inside the member state dir the metal persist set
/// already carries — the blobs survive a reboot the same way the identity
/// key does.
pub const STATE: &str = "/var/lib/012-member/blobs";

/// The store module's shared state: the blob store and the fact index.
/// Cloning shares both.
#[derive(Clone)]
pub struct Store {
    pub blobs: FsStore,
    pub index: fold::Index,
    armed: gc::Armed,
}

impl Store {
    /// Open the store with GC enabled. Every sweep aborts until [`arm`]
    /// hands the mark its log and grace window — fail-safe from the first
    /// tick.
    ///
    /// [`arm`]: Store::arm
    pub async fn open(dir: &Path) -> Result<Self> {
        Self::open_every(dir, gc::INTERVAL).await
    }

    /// [`open`](Store::open) with the sweep interval named — the store proof
    /// runs real sweeps in milliseconds rather than hours.
    pub(crate) async fn open_every(dir: &Path, interval: Duration) -> Result<Self> {
        let armed = gc::Armed::default();
        let mut options = Options::new(dir);
        options.gc = Some(GcConfig {
            interval,
            add_protected: Some(gc::protect(
                armed.clone(),
                tokio::runtime::Handle::current(),
            )),
        });
        let blobs = FsStore::load_with_opts(dir.join("blobs.db"), options)
            .await
            .with_context(|| format!("opening the blob store at {}", dir.display()))?;
        Ok(Self {
            blobs,
            index: fold::Index::default(),
            armed,
        })
    }

    /// The provider half, mounted on the member's one router under the
    /// vendored [`ALPN`]: every member serves whatever blobs it holds.
    pub fn protocol(&self) -> BlobsProtocol {
        BlobsProtocol::new(&self.blobs, None)
    }

    /// Arm the sweep. A second arm is ignored — the first log wins.
    pub fn arm(&self, sweep: gc::Sweep) {
        let _ = self.armed.set(sweep);
    }
}
