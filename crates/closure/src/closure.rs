//! [`Closure`]: the closure of a store path in the blob store, added from nix's store and
//! installed into it.

use std::fmt;
use std::future;
use std::io;

use bao_tree::io::BaoContentItem;
use bytes::Bytes;
use futures_util::StreamExt as _;
use identity::{EndpointId, Format};
use iroh::Endpoint;
use iroh::endpoint::Connection;
use iroh_blobs::api::TempTag;
use iroh_blobs::get::request::{GetBlobItem, get_blob};
use iroh_blobs::hashseq::HashSeq;
use iroh_blobs::{BlobFormat, Hash, HashAndFormat};
use nix::{Daemon, PathInfo, StorePath};
use object::Store;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncRead;
use tokio_util::io::{ReaderStream, StreamReader};
use tracing::warn;

use crate::error::{Error, Result};

/// The length of the pipe a NAR crosses from the daemon into the blob store.
const PIPE: usize = 64 * 1024;

/// A closure's first blob: what the store records of each of its paths, each after the paths it
/// refers to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Metadata(Vec<PathInfo>);

impl Format for Metadata {
    const NAME: &'static str = "a closure's metadata";
}

/// The closure of a store path in the blob store: the hash of the iroh-blobs hash sequence that
/// holds it, its metadata first and one NAR per path after, in the metadata's order.
///
/// A system's closure is one, and so is the closure of a system's derivation, its `.drv` file.
/// [`Closure::add`] adds one from nix's store, and a record names one. `Display` writes the hash's
/// hex, and serde writes the hash. As iroh-blobs' content a closure is its hash, read as a hash
/// sequence, which is how a blob store tags, fetches and observes one.
///
/// # Examples
///
/// `belmont apply` serves the closure of a system's derivation from memory until an object host
/// holds it:
///
/// ```no_run
/// use closure::Closure;
/// use identity::EndpointId;
/// use iroh::Endpoint;
/// use iroh::protocol::Router;
/// use nix::{Daemon, StorePath};
/// use object::Store;
///
/// # async fn publish(endpoint: Endpoint, drv_path: StorePath, object: EndpointId) -> closure::Result<Closure> {
/// let store = Store::memory(&endpoint);
/// let router = Router::builder(endpoint).accept(object::ALPN, store.clone()).spawn();
/// let held = Closure::add(&store, &drv_path, &mut Daemon::connect().await?).await?;
/// let closure = Closure::from(held.hash());
/// // Append the record that names `closure`, then:
/// store.await_completion(closure, object).await?;
/// # Ok(closure)
/// # }
/// ```
///
/// A host installs the closure its `Deploy` names when its store lacks the system, through its
/// blob store when it holds one:
///
/// ```no_run
/// use closure::Closure;
/// use identity::EndpointId;
/// use iroh::Endpoint;
/// use nix::{Daemon, System};
/// use object::Store;
///
/// # async fn converge(system: System, closure: Closure, store: Option<Store>, endpoint: Endpoint, objects: Vec<EndpointId>) -> closure::Result<()> {
/// let mut daemon = Daemon::connect().await?;
/// if daemon.query_path_info(system.store_path()).await?.is_none() {
///     closure.install(store.as_ref(), &endpoint, objects, &mut daemon).await?;
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Closure(Hash);

impl Closure {
    /// Adds the closure of `store_path` to `store` from the store `daemon` holds: its metadata,
    /// then each path's NAR, as each streams from the daemon, then the hash sequence over them
    /// all. Returns the temporary tag that holds the closure, whose hash is the closure's.
    ///
    /// Equal closures add as equal hash sequences. The closure stays while the tag lives, or while
    /// a tag of `store` names it.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`] when the daemon fails to read the closure, and [`Error::Object`] when the
    /// store fails to take a blob.
    pub async fn add(
        store: &Store,
        store_path: &StorePath,
        daemon: &mut Daemon,
    ) -> Result<TempTag> {
        let metadata = Metadata(store_path.closure(daemon).await?);
        let mut held = vec![store.add_bytes(metadata.encode()).temp_tag().await?];
        for path_info in &metadata.0 {
            let (nar, sink) = tokio::io::simplex(PIPE);
            let add = async {
                let added = store.add_stream(ReaderStream::new(nar)).await;
                added.temp_tag().await
            };
            let (added, sent) = tokio::join!(add, daemon.nar_from_path(path_info, sink));
            sent?;
            held.push(added?);
        }
        let sequence: HashSeq = held.iter().map(TempTag::hash).collect();
        let added = store.add_bytes_with_opts((sequence.into_inner(), BlobFormat::HashSeq));
        Ok(added.temp_tag().await?)
    }

    /// Adds the closure to the store `daemon` holds: its metadata, then each path the store lacks
    /// from its NAR, in the metadata's order. `endpoint`'s own id is left out of `providers`.
    ///
    /// With `store`, the host's blob store, the closure is fetched into it from `providers` when
    /// it lacks any of it ([`Store::fetch`]), and installed from its blobs, in process, held by a
    /// temporary tag from before the fetch until its last path is in nix's store, so the
    /// collector takes no blob of it meanwhile. Without a blob store, or when `store` fails to
    /// fetch the closure or to read a blob of it, the paths still lacking are streamed from the
    /// first of `providers` that serves them, each dialled with `endpoint`.
    ///
    /// Each path is a temporary root of `daemon`'s connection from before the store is asked for
    /// it, so the garbage collector keeps every path a later path refers to. BLAKE3 verifies
    /// every blob against the closure's hash as it arrives, and the daemon holds each NAR to the
    /// hash and size the metadata records, so a path enters the store only whole. A provider that
    /// fails part way leaves the paths it added and the connection to the daemon ready, and the
    /// next provider adds the rest.
    ///
    /// # Errors
    ///
    /// The last provider's refusal: [`Error::Connect`] when it is unreachable, [`Error::Fetch`]
    /// when it fails to serve a blob, [`Error::Metadata`] and [`Error::Layout`] when the closure
    /// departs from its layout, and [`Error::Nix`] when the daemon refuses a path.
    /// [`Error::NoProvider`] when `providers` holds no id but `endpoint`'s.
    pub async fn install(
        &self,
        store: Option<&Store>,
        endpoint: &Endpoint,
        providers: impl IntoIterator<Item = EndpointId>,
        daemon: &mut Daemon,
    ) -> Result<()> {
        let own = endpoint.id();
        let providers = providers.into_iter().filter(|provider| *provider != own);
        let providers: Vec<EndpointId> = providers.collect();
        if let Some(store) = store {
            let installed = async {
                let _held = store.tags().temp_tag(*self).await;
                let _held = _held.map_err(object::Error::from)?;
                store.fetch(*self, providers.iter().copied()).await?;
                self.install_from(store, daemon).await
            };
            let Err(error) = installed.await else {
                return Ok(());
            };
            warn!(closure = %self, %error, "installing from the blob store; streaming from the providers");
        }
        let mut refusal = None;
        for provider in providers {
            let installed = async {
                let connection = endpoint
                    .connect(provider, object::ALPN)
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
    async fn install_from(&self, blobs: &impl Source, daemon: &mut Daemon) -> Result<()> {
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
    fn layout(&self, sequence: Bytes) -> Result<(Hash, Vec<Hash>)> {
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

/// Where an installation reads a closure's blobs: a provider over a connection, or the host's own
/// blob store in process.
trait Source {
    /// Returns the blob `hash` whole.
    async fn bytes(&self, hash: Hash) -> Result<Bytes>;

    /// Returns the blob `hash` as a reader of its bytes.
    fn reader(&self, hash: Hash) -> impl AsyncRead + Unpin;
}

impl Source for Store {
    async fn bytes(&self, hash: Hash) -> Result<Bytes> {
        Ok(self.get_bytes(hash).await?)
    }

    fn reader(&self, hash: Hash) -> impl AsyncRead + Unpin {
        self.blobs().reader(hash)
    }
}

/// A provider's blobs of `closure` over a connection to it, each chunk verified as it arrives.
struct Provider {
    closure: Closure,
    provider: EndpointId,
    connection: Connection,
}

impl Source for Provider {
    async fn bytes(&self, hash: Hash) -> Result<Bytes> {
        let fetched = get_blob(self.connection.clone(), hash).await;
        fetched.map_err(|source| Error::Fetch {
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
