//! The store module: bytes as the member's floor protocol — a blob store
//! every member serves on the mesh, an index folded from closure facts, and
//! the loopback substituter face nix reads through.

pub mod face;
pub mod fold;
pub mod ingest;
#[cfg(test)]
mod tests;

use std::path::Path;

use anyhow::{Context, Result};
use iroh_blobs::BlobsProtocol;
use iroh_blobs::store::fs::FsStore;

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
}

impl Store {
    pub async fn open(dir: &Path) -> Result<Self> {
        let blobs = FsStore::load(dir)
            .await
            .with_context(|| format!("opening the blob store at {}", dir.display()))?;
        Ok(Self {
            blobs,
            index: fold::Index::default(),
        })
    }

    /// The provider half, mounted on the member's one router under the
    /// vendored [`ALPN`]: every member serves whatever blobs it holds.
    pub fn protocol(&self) -> BlobsProtocol {
        BlobsProtocol::new(&self.blobs, None)
    }
}
