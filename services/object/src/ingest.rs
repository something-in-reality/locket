//! Ingest: after a build, every store path of a closure enters the blob store
//! as its NAR, and the closure itself enters it as one hash sequence over
//! those blobs. The metadata channel is the log, and no registration protocol
//! exists.

use iroh_blobs::api::blobs::AddBytesOptions;
use iroh_blobs::api::{Error as BlobsError, TempTag};
use iroh_blobs::hashseq::HashSeq;
use iroh_blobs::{BlobFormat, Hash};
use protocol::{PathInfo, StorePath};

use crate::Store;
use crate::error::Result;

/// One ingested closure: the hash sequence naming every member blob, the path
/// info of each member, and the pin holding the lot.
///
/// The pin is the crate's own temp tag over the hash sequence, so it protects
/// every member through the sequence the store already traverses. Dropping it
/// releases them, so an ingest that failed part way, or whose records never
/// reached the log, leaves nothing rooted and the sweep collects the bytes on
/// its own schedule. Hold it until the `Deploy` naming [`blob`](Closure::blob)
/// is on the log: that record is what the mark re-derives the closure from,
/// and until it lands nothing else keeps the bytes.
///
/// The two answers are public fields and the pin is not: a public field is
/// fine where the type has no path into an invariant-carrying one, and these
/// two are values a caller publishes. The pin is the invariant, so it is
/// private and released by dropping the whole.
#[derive(Debug)]
pub struct Closure {
    /// The hash sequence over the closure's member blobs, in the order
    /// `nix path-info --recursive` answers: the whole closure's address.
    pub blob: Hash,
    /// One per store path, publishable as they are.
    pub path_infos: Vec<PathInfo>,
    /// Released once a record names the closure.
    _pin: TempTag,
}

impl Closure {
    /// Returns the closure `path_infos` name: one hash sequence over the blobs
    /// they name, in the order they arrive, pinned in `store`.
    ///
    /// The blobs are already the store's — [`Store::ingest`] is the reader
    /// that puts them there — and something must hold them until this
    /// returns, because only the sequence protects them afterwards.
    pub(crate) async fn new(store: &Store, path_infos: Vec<PathInfo>) -> Result<Self> {
        let sequence: HashSeq = path_infos
            .iter()
            .map(|info| Hash::from(*info.blob.as_bytes()))
            .collect();
        let pin = store
            .blobs
            .add_bytes_with_opts(AddBytesOptions {
                data: sequence.into(),
                format: BlobFormat::HashSeq,
            })
            .temp_tag()
            .await?;
        Ok(Closure {
            blob: pin.hash(),
            path_infos,
            _pin: pin,
        })
    }
}

impl Store {
    /// Ingests `toplevel`'s closure and returns it as one object.
    ///
    /// The narinfo is always the fresh `nix path-info` one, so a record states
    /// what this store just read rather than what an earlier ingest recorded.
    /// What the index buys is the dump: a store path's NAR is a function of
    /// the path, so a blob this store already holds under the indexed ref is
    /// the same bytes.
    ///
    /// A NAR is never whole in memory: the dump is a stream and the store
    /// takes it as one, so a truncated run ends on its refusal and leaves no
    /// blob and no tag.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when a query refuses or prints
    /// something this host does not read, and
    /// [`Error::Blobs`](crate::Error::Blobs) when the store does not take a
    /// nar.
    pub async fn ingest(&self, toplevel: &StorePath) -> Result<Closure> {
        let paths = belmont_nix::path_info(toplevel).await?;
        let mut path_infos = Vec::new();
        // Each member is pinned as it lands and released only once the
        // sequence naming them all exists, so a sweep cannot take one in
        // between.
        let mut members = Vec::new();
        for (store_path, info) in paths {
            let held = match self.index.blob(store_path.digest()) {
                Some(blob)
                    if self
                        .blobs
                        .blobs()
                        .has(blob)
                        .await
                        .map_err(BlobsError::from)? =>
                {
                    self.blobs
                        .tags()
                        .temp_tag(blob)
                        .await
                        .map_err(BlobsError::from)?
                }
                _ => {
                    let nar = belmont_nix::dump(&store_path)?;
                    self.blobs.add_stream(nar).await.temp_tag().await?
                }
            };
            let blob = held.hash();
            members.push(held);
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
        let closure = Closure::new(self, path_infos).await?;
        drop(members);
        Ok(closure)
    }

    /// Returns the closure `path_infos` name, pinned in this store: the half
    /// of [`ingest`](Store::ingest) that does not run nix.
    ///
    /// The seam a consumer's tests stand a scripted ingest across, gated so a
    /// caller of it is visible in a manifest rather than only in a `pub`.
    ///
    /// # Errors
    ///
    /// [`Error::Blobs`](crate::Error::Blobs) when the store does not take the
    /// sequence.
    #[cfg(feature = "fixture")]
    pub async fn closure(&self, path_infos: Vec<PathInfo>) -> Result<Closure> {
        Closure::new(self, path_infos).await
    }
}
