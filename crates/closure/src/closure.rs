//! A store path's closure in the blob store: [`add`] and [`install`].

use std::future;
use std::io;

use bao_tree::io::BaoContentItem;
use bytes::Bytes;
use futures_util::StreamExt as _;
use identity::{EndpointId, Format, Report};
use iroh::Endpoint;
use iroh::endpoint::Connection;
use iroh_blobs::api::TempTag;
use iroh_blobs::get::request::{GetBlobItem, get_blob};
use iroh_blobs::hashseq::HashSeq;
use iroh_blobs::{BlobFormat, Hash, HashAndFormat};
use nix::{Daemon, PathInfo, StorePath};
use object::Store;
use protocol::Closure;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncRead;
use tokio_util::io::{InspectReader, ReaderStream, StreamReader};
use tracing::warn;

use crate::error::{Error, Result};

/// The length of the pipe a NAR crosses from the daemon into the blob store.
const PIPE: usize = 64 * 1024;

/// A closure's first blob: the [`PathInfo`] of each path, each after its references.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Metadata(Vec<PathInfo>);

impl Format for Metadata {
    const NAME: &'static str = "a closure's metadata";
    const VERSION: u32 = 2;
}

/// Adds the closure of `store_path` from `daemon`'s store to `store`, returning the closure and a
/// temporary tag that holds it.
///
/// Equal closures add as equal hash sequences. The closure stays while the tag lives or a tag of
/// `store` names it.
///
/// # Errors
///
/// [`Error::Nix`] if the daemon fails, and [`Error::Object`] if the store refuses a blob.
///
/// # Examples
///
/// `locket deploy` serves the closure of a system's derivation from memory until an object host
/// holds it:
///
/// ```no_run
/// use identity::EndpointId;
/// use iroh::Endpoint;
/// use iroh::protocol::Router;
/// use nix::{Daemon, StorePath};
/// use object::Store;
/// use protocol::Closure;
///
/// # async fn publish(endpoint: Endpoint, drv_path: StorePath, object: EndpointId) -> closure::Result<Closure> {
/// let store = Store::memory(&endpoint);
/// let router = Router::builder(endpoint).accept(object::ALPN, store.clone()).spawn();
/// let (closure, _held) = closure::add(&store, &drv_path, &mut Daemon::connect(Daemon::SOCKET).await?).await?;
/// // Append the record that names `closure`, then:
/// store.await_completion(closure::content(closure), object).await?;
/// # Ok(closure)
/// # }
/// ```
pub async fn add(
    store: &Store,
    store_path: &StorePath,
    daemon: &mut Daemon,
) -> Result<(Closure, TempTag)> {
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
    let held = added.temp_tag().await?;
    Ok((Closure::from(*held.hash().as_bytes()), held))
}

/// Returns `closure` as iroh-blobs content, a hash sequence, by which a blob store tags, fetches
/// and awaits it.
#[must_use]
pub fn content(closure: Closure) -> HashAndFormat {
    HashAndFormat::hash_seq(Hash::from_bytes(closure.into()))
}

/// Adds `closure` to `daemon`'s store: each path the store lacks, from its NAR, in order. Calls
/// `progress` with the bytes of the closure's NARs the store holds and their total, the closure's
/// NAR size, which its metadata states: once the metadata is read, as each NAR streams in, and as
/// each path is found held.
///
/// With `store`, the host's blob store, the closure is fetched into it from `providers`
/// ([`Store::fetch`]) and installed from its blobs, held by a temporary tag until its last path is
/// in nix's store. Otherwise, or if the blob store fails, the missing paths stream from the first
/// of `providers` that serves them, dialled with `endpoint`; `endpoint`'s own id is skipped.
///
/// A path enters the store only whole: BLAKE3 verifies each blob as it arrives, and the daemon
/// checks each NAR against the metadata. Each path is a temporary root from before it is
/// requested, so the garbage collector keeps every path a later one refers to. A provider that
/// fails part way leaves its paths added, and the next adds the rest.
///
/// # Errors
///
/// - [`Error::Unserved`] with the last provider's failure if no provider served the closure.
/// - [`Error::NoProvider`] if `providers` names none but `endpoint`.
/// - [`Error::Nix`] with [`nix::Error::Daemon`] if the connection to the daemon fails, which no
///   other provider is tried after.
///
/// # Examples
///
/// A host installs the closure its `Deploy` names when its store lacks the system, through its
/// blob store when it holds one:
///
/// ```no_run
/// use identity::EndpointId;
/// use iroh::Endpoint;
/// use nix::{Daemon, System};
/// use object::Store;
/// use protocol::Closure;
///
/// # async fn converge(system: System, closure: Closure, store: Option<Store>, endpoint: Endpoint, objects: Vec<EndpointId>) -> closure::Result<()> {
/// let mut daemon = Daemon::connect(Daemon::SOCKET).await?;
/// if daemon.query_path_info(system.store_path()).await?.is_none() {
///     let progress = |held, total| println!("{held} of {total} bytes");
///     closure::install(closure, store.as_ref(), &endpoint, objects, &mut daemon, progress).await?;
/// }
/// # Ok(())
/// # }
/// ```
pub async fn install(
    closure: Closure,
    store: Option<&Store>,
    endpoint: &Endpoint,
    providers: impl IntoIterator<Item = EndpointId>,
    daemon: &mut Daemon,
    mut progress: impl FnMut(u64, u64),
) -> Result<()> {
    let own = endpoint.id();
    let providers = providers.into_iter().filter(|provider| *provider != own);
    let providers: Vec<EndpointId> = providers.collect();
    if let Some(store) = store {
        let installed = async {
            let held = store.tags().temp_tag(content(closure)).await;
            let _held = held.map_err(object::Error::from)?;
            store
                .fetch(content(closure), providers.iter().copied())
                .await?;
            install_from(closure, store, daemon, &mut progress).await
        };
        let Err(error) = installed.await else {
            return Ok(());
        };
        warn!(%closure, error = %Report::new(&error), "failed to install from blob store");
    }
    let mut refusal = None;
    for provider in providers {
        let installed = async {
            let connection = endpoint
                .connect(provider, object::ALPN)
                .await
                .map_err(|source| Error::Connect { provider, source })?;
            let blobs = Provider {
                closure,
                provider,
                connection,
            };
            install_from(closure, &blobs, daemon, &mut progress).await
        };
        match installed.await {
            Ok(()) => return Ok(()),
            Err(error @ Error::Nix(nix::Error::Daemon(_))) => return Err(error),
            Err(error) => refusal = Some(error),
        }
    }
    Err(match refusal {
        Some(source) => Error::Unserved {
            closure,
            source: Box::new(source),
        },
        None => Error::NoProvider { closure },
    })
}

/// Adds `closure` to `daemon`'s store from `blobs`: each path the store lacks, in order, calling
/// `progress` as [`install`] does.
async fn install_from(
    closure: Closure,
    blobs: &impl Source,
    daemon: &mut Daemon,
    progress: &mut impl FnMut(u64, u64),
) -> Result<()> {
    let sequence = blobs.bytes(Hash::from_bytes(closure.into())).await?;
    let (metadata, nars) = layout(closure, sequence)?;
    let Metadata(path_infos) =
        Metadata::decode(&blobs.bytes(metadata).await?).map_err(|error| Error::Metadata {
            closure,
            source: Box::new(error),
        })?;
    if nars.len() != path_infos.len() {
        return Err(Error::Layout {
            closure,
            found: format!("{} NARs for {} paths", nars.len(), path_infos.len()),
        });
    }
    let total = path_infos.iter().map(|path_info| path_info.nar_size).sum();
    let mut held = 0;
    progress(held, total);
    for (path_info, nar) in path_infos.iter().zip(nars) {
        daemon.add_temp_root(&path_info.store_path).await?;
        if daemon
            .query_path_info(&path_info.store_path)
            .await?
            .is_none()
        {
            let mut streamed = held;
            let reader = InspectReader::new(blobs.reader(nar), |chunk: &[u8]| {
                streamed += chunk.len() as u64;
                progress(streamed, total);
            });
            daemon.add_to_store_nar(path_info, reader).await?;
        }
        held += path_info.nar_size;
        progress(held, total);
    }
    Ok(())
}

/// Returns the hashes of `closure`'s hash sequence `sequence`: its metadata's, then each NAR's.
///
/// # Errors
///
/// [`Error::Layout`] if `sequence` is not a non-empty sequence of hashes.
fn layout(closure: Closure, sequence: Bytes) -> Result<(Hash, Vec<Hash>)> {
    let refused = |found: &str| Error::Layout {
        closure,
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

/// Where an installation reads a closure's blobs: a provider, or the host's own blob store.
trait Source {
    /// Returns the blob `hash` whole.
    async fn bytes(&self, hash: Hash) -> Result<Bytes>;

    /// Returns a reader of the blob `hash`.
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

/// A provider's blobs of `closure`, each chunk verified as it arrives.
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use nix::{NarHash, StorePath};

    use super::*;

    const CA: &str = "fixed:r:sha256:1b8m03r63zqhnjf7l5wnldhh7c134ap5vpj0850ymkq1iyzicy5s";
    const SIGNATURE: &str = "cache.nixos.org-1:c2lnbmF0dXJl";

    fn store_path(text: &str) -> StorePath {
        text.parse().expect("a store path")
    }

    // The metadata blob is the version, then postcard's encoding of each path's info: the path,
    // the NAR hash in SRI, the NAR size, the references, the content address, if any, and the
    // signatures.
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
                ca: Some(CA.parse().expect("a content address")),
                signatures: BTreeSet::from([SIGNATURE.to_owned()]),
            },
            PathInfo {
                store_path: hello.clone(),
                nar_hash: NarHash::from([2; 32]),
                nar_size: 8,
                references: BTreeSet::from([glibc.clone(), hello.clone()]),
                ca: None,
                signatures: BTreeSet::new(),
            },
        ]);
        let string = |text: &str| format!("{:02x}{}", text.len(), hex::encode(text));
        let known = format!(
            "01\
             02\
             {glibc}{one}ac02\
             00\
             01{ca}\
             01{signature}\
             {hello}{two}08\
             02{aaaa}{bbbb}\
             00\
             00",
            ca = string(CA),
            signature = string(SIGNATURE),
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
