//! [`Closure`]: a system's closure in the object store, and its installation into nix's store.

use std::fmt;
use std::future;
use std::io;

use bao_tree::io::BaoContentItem;
use futures_util::StreamExt as _;
use identity::{EndpointId, Format};
use iroh::Endpoint;
use iroh::endpoint::Connection;
use iroh_blobs::get::request::{GetBlobItem, get_blob};
use iroh_blobs::hashseq::HashSeq;
use iroh_blobs::{ALPN, Hash, HashAndFormat};
use nix::{Daemon, PathInfo};
use serde::{Deserialize, Serialize};
use tokio_util::io::StreamReader;

use crate::error::{Error, Result};

/// A closure's first blob: what the store records of each of its paths, each after the paths it
/// refers to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Metadata(pub(crate) Vec<PathInfo>);

impl Format for Metadata {
    const NAME: &'static str = "a closure's metadata";
}

/// A system's closure in the object store: the hash of the iroh-blobs hash sequence that holds
/// it, its metadata first and one NAR per path after, in the metadata's order.
///
/// `server::Store::add` adds one from the store, and a `Deploy` names one. `Display` writes the
/// hash's hex, and serde writes the hash.
///
/// # Examples
///
/// A host installs the closure its `Deploy` names from an object host:
///
/// ```no_run
/// use identity::EndpointId;
/// use iroh::Endpoint;
/// use nix::Daemon;
/// use object::Closure;
///
/// # async fn converge(closure: Closure, endpoint: Endpoint, object: EndpointId) -> object::Result<()> {
/// let mut daemon = Daemon::connect().await?;
/// closure.install(&endpoint, object, &mut daemon).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Closure(Hash);

impl Closure {
    /// Adds the closure to the store `daemon` holds: reads its metadata from `provider`, an
    /// object host dialled with `endpoint`, and adds each path the store lacks from its NAR,
    /// fetched from `provider` as it streams, in the metadata's order.
    ///
    /// Each path is a temporary root of `daemon`'s connection from before the store is asked for
    /// it, so the garbage collector keeps every path a later path refers to. BLAKE3 verifies every
    /// blob against the closure's hash as it arrives, and the daemon holds each NAR to the hash and
    /// size the metadata records, so a path enters the store only whole.
    ///
    /// # Errors
    ///
    /// [`Error::Connect`] when `provider` is unreachable, [`Error::Fetch`] when it fails to serve
    /// a blob, [`Error::Metadata`] and [`Error::Layout`] when the closure departs from its
    /// layout, and [`Error::Nix`] when the daemon refuses a path.
    pub async fn install(
        &self,
        endpoint: &Endpoint,
        provider: EndpointId,
        daemon: &mut Daemon,
    ) -> Result<()> {
        let connection = endpoint
            .connect(provider, ALPN)
            .await
            .map_err(|source| Error::Connect { provider, source })?;
        let fetch = |source| Error::Fetch {
            closure: *self,
            provider,
            source,
        };
        let sequence = get_blob(connection.clone(), self.0).await.map_err(fetch)?;
        let mut hashes = HashSeq::try_from(sequence)
            .map_err(|_| Error::Layout {
                closure: *self,
                found: "a hash sequence of other than whole hashes".to_owned(),
            })?
            .into_iter();
        let metadata = hashes.next().ok_or(Error::Layout {
            closure: *self,
            found: "an empty hash sequence".to_owned(),
        })?;
        let metadata = get_blob(connection.clone(), metadata)
            .await
            .map_err(fetch)?;
        let Metadata(path_infos) =
            Metadata::decode(&metadata).map_err(|source| Error::Metadata {
                closure: *self,
                source: Box::new(source),
            })?;
        let nars: Vec<Hash> = hashes.collect();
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
                    .add_to_store_nar(path_info, nar_reader(connection.clone(), nar))
                    .await?;
            }
        }
        Ok(())
    }
}

/// Returns the blob `hash` from `connection` as a reader of its bytes, each chunk verified as it
/// arrives.
fn nar_reader(connection: Connection, hash: Hash) -> impl tokio::io::AsyncRead + Unpin {
    let bytes = get_blob(connection, hash).filter_map(|item| {
        future::ready(match item {
            GetBlobItem::Item(BaoContentItem::Leaf(leaf)) => Some(Ok(leaf.data)),
            GetBlobItem::Item(BaoContentItem::Parent(_)) | GetBlobItem::Done(_) => None,
            GetBlobItem::Error(error) => Some(Err(io::Error::other(error))),
        })
    });
    StreamReader::new(bytes)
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
