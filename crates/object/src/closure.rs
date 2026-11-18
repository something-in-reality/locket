//! [`Closure`]: the closure of a store path in the object store, and its installation into nix's
//! store.

use std::fmt;
use std::future;
use std::io;

use bao_tree::io::BaoContentItem;
use bytes::Bytes;
use futures_util::StreamExt as _;
use identity::{EndpointId, Format};
use iroh::Endpoint;
use iroh::endpoint::Connection;
use iroh_blobs::get::request::{GetBlobItem, get_blob};
use iroh_blobs::hashseq::HashSeq;
use iroh_blobs::{ALPN, Hash, HashAndFormat};
use nix::{Daemon, PathInfo};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncRead;
use tokio_util::io::StreamReader;

use crate::error::{Error, Result};

/// A closure's first blob: what the store records of each of its paths, each after the paths it
/// refers to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Metadata(pub(crate) Vec<PathInfo>);

impl Format for Metadata {
    const NAME: &'static str = "a closure's metadata";
}

/// The closure of a store path in the object store: the hash of the iroh-blobs hash sequence that
/// holds it, its metadata first and one NAR per path after, in the metadata's order.
///
/// A system's closure is one, and so is the closure of a system's derivation, its `.drv` file.
/// `server::Store::add` adds one from nix's store, and a record names one.
/// `Display` writes the hash's hex, and serde writes the hash.
///
/// # Examples
///
/// A host without a blob store installs the closure its `Deploy` names when its store lacks the
/// system, from the first object host that serves it:
///
/// ```no_run
/// use identity::EndpointId;
/// use iroh::Endpoint;
/// use nix::{Daemon, System};
/// use object::Closure;
///
/// # async fn converge(system: System, closure: Closure, endpoint: Endpoint, objects: Vec<EndpointId>) -> object::Result<()> {
/// let mut daemon = Daemon::connect().await?;
/// if daemon.query_path_info(system.store_path()).await?.is_none() {
///     closure.install(&endpoint, objects, &mut daemon).await?;
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Closure(Hash);

impl Closure {
    /// Adds the closure to the store `daemon` holds, streamed from the first of `providers` that
    /// serves it, each dialled with `endpoint`. `endpoint`'s own id is left out of `providers`.
    ///
    /// Reads the closure's metadata, then adds each path the store lacks from its NAR as it
    /// streams, in the metadata's order. Each path is a temporary root of `daemon`'s connection
    /// from before the store is asked for it, so the garbage collector keeps every path a later
    /// path refers to. BLAKE3 verifies every blob against the closure's hash as it arrives, and
    /// the daemon holds each NAR to the hash and size the metadata records, so a path enters the
    /// store only whole. A provider that fails part way leaves the paths it added and the
    /// connection to the daemon ready, and the next provider adds the rest.
    ///
    /// # Errors
    ///
    /// The last provider's refusal: [`Error::Connect`] when it is unreachable, [`Error::Fetch`]
    /// when it fails to serve a blob, [`Error::Metadata`] and [`Error::Layout`] when the closure
    /// departs from its layout, and [`Error::Nix`] when the daemon refuses a path.
    /// [`Error::NoProvider`] when `providers` holds no id but `endpoint`'s.
    pub async fn install(
        &self,
        endpoint: &Endpoint,
        providers: impl IntoIterator<Item = EndpointId>,
        daemon: &mut Daemon,
    ) -> Result<()> {
        let mut refusal = None;
        for provider in others(endpoint, providers) {
            let installed = async {
                let connection = endpoint
                    .connect(provider, ALPN)
                    .await
                    .map_err(|source| Error::Connect { provider, source })?;
                let blobs = Provider {
                    closure: *self,
                    provider,
                    connection,
                };
                self.install_from(&blobs, daemon).await
            };
            match installed.await {
                Ok(()) => return Ok(()),
                Err(error) => refusal = Some(error),
            }
        }
        Err(refusal.unwrap_or(Error::NoProvider { closure: *self }))
    }

    /// Adds the closure to the store `daemon` holds from `blobs`: its metadata, then the NAR of
    /// each path the store lacks, in the metadata's order.
    pub(crate) async fn install_from(
        &self,
        blobs: &impl Source,
        daemon: &mut Daemon,
    ) -> Result<()> {
        let (metadata, nars) = self.layout(blobs.bytes(self.0).await?)?;
        let Metadata(path_infos) =
            Metadata::decode(&blobs.bytes(metadata).await?).map_err(|error| Error::Metadata {
                closure: *self,
                source: Box::new(error),
            })?;
        if nars.len() != path_infos.len() {
            return Err(Error::Layout {
                closure: *self,
                found: format!("{} NARs for {} paths", nars.len(), path_infos.len()),
            });
        }
        for (path_info, nar) in path_infos.iter().zip(nars) {
            daemon.add_temp_root(&path_info.store_path).await?;
            if daemon
                .query_path_info(&path_info.store_path)
                .await?
                .is_none()
            {
                daemon
                    .add_to_store_nar(path_info, blobs.reader(nar))
                    .await?;
            }
        }
        Ok(())
    }

    /// Returns the hashes of `sequence`, the closure's hash sequence: its metadata's, then each
    /// NAR's.
    ///
    /// # Errors
    ///
    /// [`Error::Layout`] when `sequence` holds other than whole hashes, or none.
    pub(crate) fn layout(&self, sequence: Bytes) -> Result<(Hash, Vec<Hash>)> {
        let refused = |found: &str| Error::Layout {
            closure: *self,
            found: found.to_owned(),
        };
        let mut hashes = HashSeq::try_from(sequence)
            .map_err(|_| refused("a hash sequence of other than whole hashes"))?
            .into_iter();
        let metadata = hashes
            .next()
            .ok_or_else(|| refused("an empty hash sequence"))?;
        Ok((metadata, hashes.collect()))
    }
}

/// Returns each of `providers` but `endpoint`'s own id, which iroh refuses to dial.
pub(crate) fn others(
    endpoint: &Endpoint,
    providers: impl IntoIterator<Item = EndpointId>,
) -> impl Iterator<Item = EndpointId> {
    let own = endpoint.id();
    providers
        .into_iter()
        .filter(move |provider| *provider != own)
}

/// Where an installation reads a closure's blobs: a provider over a connection, or an object host's
/// own store in process.
pub(crate) trait Source {
    /// Returns the blob `hash` whole.
    async fn bytes(&self, hash: Hash) -> Result<Bytes>;

    /// Returns the blob `hash` as a reader of its bytes.
    fn reader(&self, hash: Hash) -> impl AsyncRead + Unpin;
}

/// A provider's blobs over a connection to it, each chunk verified as it arrives.
struct Provider {
    closure: Closure,
    provider: EndpointId,
    connection: Connection,
}

impl Source for Provider {
    async fn bytes(&self, hash: Hash) -> Result<Bytes> {
        get_blob(self.connection.clone(), hash)
            .await
            .map_err(|source| Error::Fetch {
                closure: self.closure,
                provider: self.provider,
                source: Box::new(source),
            })
    }

    fn reader(&self, hash: Hash) -> impl AsyncRead + Unpin {
        let bytes = get_blob(self.connection.clone(), hash).filter_map(|item| {
            future::ready(match item {
                GetBlobItem::Item(BaoContentItem::Leaf(leaf)) => Some(Ok(leaf.data)),
                GetBlobItem::Item(BaoContentItem::Parent(_)) | GetBlobItem::Done(_) => None,
                GetBlobItem::Error(error) => Some(Err(io::Error::other(error))),
            })
        });
        StreamReader::new(bytes)
    }
}

impl From<Hash> for Closure {
    /// Returns the closure whose hash sequence is `hash`.
    fn from(hash: Hash) -> Self {
        Closure(hash)
    }
}

impl From<Closure> for Hash {
    /// Returns the hash of the closure's hash sequence.
    fn from(closure: Closure) -> Self {
        closure.0
    }
}

impl From<Closure> for HashAndFormat {
    /// Returns the closure as iroh-blobs addresses it: its hash, read as a hash sequence.
    fn from(closure: Closure) -> Self {
        HashAndFormat::hash_seq(closure.0)
    }
}

impl fmt::Display for Closure {
    /// Writes the hash's hex.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use nix::{NarHash, StorePath};

    use super::*;

    fn store_path(text: &str) -> StorePath {
        text.parse().expect("a store path")
    }

    // The metadata blob is the version, then postcard's encoding of each path's info: the path,
    // the NAR hash in SRI, the NAR size, and the references.
    #[test]
    fn metadata_is_the_known_answer() {
        let glibc = store_path("/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-glibc");
        let hello = store_path("/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-hello");
        let metadata = Metadata(vec![
            PathInfo {
                store_path: glibc.clone(),
                nar_hash: NarHash::from([1; 32]),
                nar_size: 300,
                references: BTreeSet::new(),
            },
            PathInfo {
                store_path: hello.clone(),
                nar_hash: NarHash::from([2; 32]),
                nar_size: 8,
                references: BTreeSet::from([glibc.clone(), hello.clone()]),
            },
        ]);
        let string = |text: &str| format!("{:02x}{}", text.len(), hex::encode(text));
        let known = format!(
            "00\
             02\
             {glibc}{one}ac02\
             00\
             {hello}{two}08\
             02{aaaa}{bbbb}",
            glibc = string(&glibc.to_string()),
            hello = string(&hello.to_string()),
            one = string(&NarHash::from([1; 32]).to_string()),
            two = string(&NarHash::from([2; 32]).to_string()),
            aaaa = string(&hello.to_string()),
            bbbb = string(&glibc.to_string()),
        );
        assert_eq!(hex::encode(metadata.encode()), known);
        let bytes = hex::decode(&known).expect("the vector is hex");
        assert_eq!(
            Metadata::decode(&bytes).expect("the vector decodes"),
            metadata
        );
    }
}
