//! Ingest: after a build, every store path of a closure enters the blob store
//! as its NAR, and the closure itself enters it as one hash sequence over
//! those blobs. A build's transcript enters it the same way, as one blob the
//! attempt's record names. The metadata channel is the log, and no
//! registration protocol exists.

use std::sync::{Arc, OnceLock};

use bytes::Bytes;
use futures_util::{Stream, StreamExt};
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
#[must_use = "a dropped pin releases the closure's blobs to the next sweep"]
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

/// One ingested blob: its address, and the pin holding it until a record
/// names it.
///
/// Dropping it releases the bytes, so an ingest whose record never reached
/// the log leaves nothing rooted and the sweep collects on its own schedule.
/// The address is a public field and the pin is not: the address is a value a
/// caller publishes, the pin is the invariant.
#[derive(Debug)]
#[must_use = "a dropped pin releases the bytes to the next sweep"]
pub struct Blob {
    /// Where the bytes sit, content-addressed.
    pub hash: Hash,
    /// Released once a record names the blob.
    _pin: TempTag,
}

impl Blob {
    /// Returns the blob `pin` holds.
    pub(crate) fn held(pin: TempTag) -> Self {
        Blob {
            hash: pin.hash(),
            _pin: pin,
        }
    }
}

impl Store {
    /// Ingests `data` as one blob, pinned until a record names it.
    ///
    /// The one way bytes enter this store. They are never whole in memory: the
    /// store takes the stream as one. Hold the answer until the record naming
    /// it is on the log.
    ///
    /// A run that ends part way is refused here. What it did write sits under
    /// the address of those bytes alone, which no record names and no tag
    /// holds, so the next sweep collects it and the address of the whole run
    /// stands empty — a truncated run is never read as a complete one.
    ///
    /// `iroh_blobs`' import closes the stream where the stream ends, and a
    /// stream that yields an error does not end: the refusal ends this one
    /// and is answered from beside it.
    ///
    /// # Errors
    ///
    /// [`Error::Io`](crate::Error::Io) when the stream ends on a refusal, and
    /// [`Error::Blobs`](crate::Error::Blobs) when the store does not take it.
    pub async fn add_stream(
        &self,
        data: impl Stream<Item = std::io::Result<Bytes>> + Send + Sync + 'static,
    ) -> Result<Blob> {
        let torn: Arc<OnceLock<std::io::Error>> = Arc::default();
        let refusal = torn.clone();
        let whole = futures_util::stream::unfold(Box::pin(data), move |mut data| {
            let refusal = refusal.clone();
            async move {
                match data.next().await? {
                    Ok(chunk) => Some((Ok(chunk), data)),
                    Err(e) => {
                        refusal.set(e).ok();
                        None
                    }
                }
            }
        });
        let pin = self.blobs.add_stream(whole).await.temp_tag().await?;
        match torn.get() {
            Some(e) => Err(std::io::Error::new(e.kind(), e.to_string()).into()),
            None => Ok(Blob::held(pin)),
        }
    }

    /// Ingests `toplevel`'s closure and returns it as one object.
    ///
    /// The narinfo is always the fresh `nix path-info` one, so a record states
    /// what this store just read rather than what an earlier ingest recorded.
    /// What the index buys is the dump: a store path's NAR is a function of
    /// the path, so a blob this store already holds under the indexed ref is
    /// the same bytes.
    ///
    /// A NAR is never whole in memory: the dump is a stream and
    /// [`add_stream`](Store::add_stream) takes it as one, so a truncated run
    /// ends on its refusal, leaves no tag, and puts nothing under the address
    /// of the whole NAR.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when a query refuses or prints
    /// something this host does not read,
    /// [`Error::Io`](crate::Error::Io) when a dump ends part way, and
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
                    Blob::held(
                        self.blobs
                            .tags()
                            .temp_tag(blob)
                            .await
                            .map_err(BlobsError::from)?,
                    )
                }
                _ => {
                    let nar = belmont_nix::dump(&store_path)?;
                    self.add_stream(nar).await?
                }
            };
            let blob = held.hash;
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
