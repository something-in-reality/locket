//! Ingest: after a build, every store path of a closure enters the blob store
//! as its NAR and becomes one `PathInfo`. The metadata channel is the log, and
//! no registration protocol exists.

use iroh_blobs::api::{Error as BlobsError, TempTag};
use protocol::{PathInfo, StorePath};

use crate::error::Result;
use crate::{Store, gc};

/// The blobs an ingest wrote or reused, pinned for as long as this value lives.
///
/// Dropping it releases them, so an ingest that failed part way, or whose
/// records never reached the log, leaves nothing rooted and the sweep collects
/// the bytes on its own schedule. A persistent tag, by contrast, is an
/// unconditional GC root with no age and no expiry: written before the publish
/// it would outlive every abandoned build, invisible to a mark that can account
/// for neither the blob nor a record naming it.
#[derive(Debug, Default)]
pub struct Pins {
    held: Vec<TempTag>,
}

impl Pins {
    /// Roots every pinned blob: the records have landed, so each takes its
    /// persistent tag and the pins are released.
    ///
    /// # Errors
    ///
    /// [`Error::Blobs`](crate::Error::Blobs) when the store does not take a
    /// tag.
    pub async fn persist(self, store: &Store) -> Result<()> {
        for pin in &self.held {
            let blob = pin.hash();
            store.blobs.tags().set(gc::root_tag(&blob), blob).await?;
        }
        Ok(())
    }
}

/// Ingests `toplevel`'s closure, pinned in `pins`, and returns the whole
/// closure's path info.
///
/// One per store path, publishable as they are.
///
/// The narinfo is always the fresh `nix path-info` one, so a record states what
/// this store just read rather than what an earlier ingest recorded. What the
/// index buys is the dump: a store path's NAR is a function of the path, so a
/// blob this store already holds under the indexed ref is the same bytes.
///
/// A NAR is never whole in memory: the dump is a stream and the store takes
/// it as one, so a truncated run ends on its refusal and leaves no blob and
/// no tag.
///
/// # Panics
///
/// Panics if the index lock was poisoned by a panicking fold handler.
///
/// # Errors
///
/// [`Error::Nix`](crate::Error::Nix) when a query refuses or prints something
/// this host does not read, and [`Error::Blobs`](crate::Error::Blobs) when the
/// store does not take a nar.
pub async fn closure(
    store: &Store,
    pins: &mut Pins,
    toplevel: &StorePath,
) -> Result<Vec<PathInfo>> {
    let paths = belmont_nix::path_info(toplevel).await?;
    let mut path_infos = Vec::new();
    for (store_path, info) in paths {
        let indexed = store
            .index
            .read()
            .expect("index lock")
            .blob(store_path.digest());
        let blob = match indexed {
            Some(blob)
                if store
                    .blobs
                    .blobs()
                    .has(blob)
                    .await
                    .map_err(BlobsError::from)? =>
            {
                pins.held.push(
                    store
                        .blobs
                        .tags()
                        .temp_tag(blob)
                        .await
                        .map_err(BlobsError::from)?,
                );
                blob
            }
            _ => {
                let nar = belmont_nix::dump(&store_path)?;
                let held = store.blobs.add_stream(nar).await.temp_tag().await?;
                let blob = held.hash();
                pins.held.push(held);
                blob
            }
        };
        path_infos.push(PathInfo {
            store_path,
            nar_hash: info.nar_hash.to_string(),
            nar_size: info.nar_size,
            references: info.references,
            signatures: info.signatures.iter().map(ToString::to_string).collect(),
            ca: info.ca.map(|ca| ca.to_string()),
            blob: protocol::Hash::from(*blob.as_bytes()),
        });
    }
    Ok(path_infos)
}
