//! A store's bucket, in memory: what the store's tags reach is uploaded, a store whose disk was
//! lost reads it back through the bucket, a peer's request waits on the restore, and an object of other
//! content than its key names is not kept.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use futures_util::stream::BoxStream;
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::{ProtocolHandler, Router};
use iroh::{Endpoint, RelayMode, SecretKey};
use iroh_blobs::api::TempTag;
use iroh_blobs::hashseq::HashSeq;
use iroh_blobs::{BlobFormat, Hash, HashAndFormat};
use object::{Bucket, Error, Prefix, Store};
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    ObjectStoreExt as _, PutMultipartOptions, PutOptions, PutPayload, PutResult,
};
use tempfile::TempDir;

/// The prefix the stores tag under.
const KEPT: Prefix = Prefix::from_static("kept");

/// A blob of more than one part of an upload, which streams up in parts.
const LARGE: usize = 9 << 20;

/// Returns `size` bytes of the keyed BLAKE3 output stream of `seed`.
fn generate(seed: u8, size: usize) -> Vec<u8> {
    let mut bytes = vec![0; size];
    blake3::Hasher::new_keyed(&[seed; 32])
        .finalize_xof()
        .fill(&mut bytes);
    bytes
}

/// Returns `bucket` as a store's bucket, keeping no space free: these tests' disks are the
/// host's.
fn backed_by(bucket: &Arc<impl ObjectStore>) -> Bucket {
    Bucket::new(bucket.clone()).with_min_free(0)
}

/// Returns a new directory and its canonical path.
fn directory() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("a directory");
    let root = dir.path().canonicalize().expect("the directory's path");
    (dir, root)
}

/// Binds an endpoint under the key of `seed` on loopback alone, with relays disabled, finding
/// others through `lookup`, which finds it.
async fn endpoint(seed: u8, lookup: &MemoryLookup) -> Endpoint {
    let endpoint = Endpoint::builder(presets::Minimal)
        .secret_key(SecretKey::from_bytes(&[seed; 32]))
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .expect("a loopback address")
        .address_lookup(lookup.clone())
        .bind()
        .await
        .expect("an endpoint");
    lookup.add_endpoint_info(endpoint.addr());
    endpoint
}

/// Returns the key of `hash` in the bucket.
fn key(hash: Hash) -> Path {
    Path::from(format!("blobs/{}", hash.to_hex()))
}

/// Returns `blobs` as a hash sequence, the bytes of the sequence and of each blob by its hash.
fn sequence(blobs: &[Vec<u8>]) -> (HashAndFormat, Vec<(Hash, Vec<u8>)>) {
    let listed: HashSeq = blobs.iter().map(Hash::new).collect();
    let bytes = listed.into_inner().to_vec();
    let root = Hash::new(&bytes);
    let mut all = vec![(root, bytes)];
    all.extend(blobs.iter().map(|blob| (Hash::new(blob), blob.clone())));
    (HashAndFormat::hash_seq(root), all)
}

/// Adds `blobs` to `store`, each held by a temporary tag until the tags drop.
async fn add(store: &Store, blobs: &[(Hash, Vec<u8>)], root: Hash) -> Vec<TempTag> {
    let mut held = Vec::new();
    for (hash, bytes) in blobs {
        let format = if *hash == root {
            BlobFormat::HashSeq
        } else {
            BlobFormat::Raw
        };
        let tag = store
            .add_bytes_with_opts((bytes.clone(), format))
            .temp_tag()
            .await
            .expect("a blob");
        assert_eq!(tag.hash(), *hash);
        held.push(tag);
    }
    held
}

/// Returns once `bucket` holds each of `hashes`.
async fn uploaded(bucket: &InMemory, hashes: impl IntoIterator<Item = Hash>) {
    let hashes: Vec<Hash> = hashes.into_iter().collect();
    let all = async {
        loop {
            let mut held = true;
            for hash in &hashes {
                held &= bucket.head(&key(*hash)).await.is_ok();
            }
            if held {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(30), all)
        .await
        .expect("the bucket holds every blob");
}

// A store uploads a hash sequence it tags, one blob of it larger than a part, and loses its
// disk. A store on a new disk over the same bucket, given no provider, reads the sequence through
// from the bucket and holds each blob byte for byte.
#[tokio::test(flavor = "multi_thread")]
async fn a_store_whose_disk_was_lost_reads_through_its_bucket() {
    let lookup = MemoryLookup::new();
    let bucket = Arc::new(InMemory::new());
    let (content, blobs) = sequence(&[b"small".to_vec(), generate(1, LARGE)]);

    let (lost, lost_root) = directory();
    let first = endpoint(1, &lookup).await;
    let store = Store::open(&lost_root, &first, Some(backed_by(&bucket)))
        .await
        .expect("a store");
    let held = add(&store, &blobs, content.hash).await;
    store.tag(&KEPT, [content]).await.expect("tagged");
    uploaded(&bucket, blobs.iter().map(|(hash, _)| *hash)).await;
    drop(held);
    ProtocolHandler::shutdown(&store).await;
    drop(store);
    drop(lost);

    let (_dir, root) = directory();
    let second = endpoint(2, &lookup).await;
    let store = Store::open(&root, &second, Some(backed_by(&bucket)))
        .await
        .expect("a store");
    store.tag(&KEPT, [content]).await.expect("tagged");
    let _held = store
        .hold(content, [])
        .await
        .expect("the bucket serves the content");
    for (hash, bytes) in &blobs {
        let read = store.get_bytes(*hash).await.expect("the blob");
        assert_eq!(read.as_ref(), bytes.as_slice(), "blob `{hash}`");
    }
    ProtocolHandler::shutdown(&store).await;
}

// A store's bucket holds a hash sequence the store does not. A peer fetching it from the store
// is served it whole: the store restores the sequence and its blobs before it admits the
// peer's request.
#[tokio::test(flavor = "multi_thread")]
async fn a_peers_request_waits_on_the_restore() {
    let lookup = MemoryLookup::new();
    let bucket = Arc::new(InMemory::new());
    let (content, blobs) = sequence(&[b"metadata".to_vec(), generate(2, 300 << 10)]);
    for (hash, bytes) in &blobs {
        bucket
            .put(&key(*hash), bytes.clone().into())
            .await
            .expect("uploaded");
    }

    let (_dir, root) = directory();
    let host = endpoint(1, &lookup).await;
    let store = Store::open(&root, &host, Some(backed_by(&bucket)))
        .await
        .expect("a store");
    let router = Router::builder(host.clone())
        .accept(object::ALPN, store.clone())
        .spawn();
    let peer = Store::memory(&endpoint(2, &lookup).await);
    peer.fetch(content, [host.id()])
        .await
        .expect("the store serves what it restores");
    for (hash, bytes) in &blobs {
        let read = peer.get_bytes(*hash).await.expect("the blob");
        assert_eq!(read.as_ref(), bytes.as_slice(), "blob `{hash}`");
    }
    router.shutdown().await.expect("the router stops");
}

// An object whose bytes hash to other than its key is not kept: a hold with no provider is
// refused as the mismatch, and the store lacks the blob.
#[tokio::test(flavor = "multi_thread")]
async fn an_object_of_other_content_is_not_kept() {
    let lookup = MemoryLookup::new();
    let bucket = Arc::new(InMemory::new());
    let hash = Hash::new(b"wanted");
    bucket
        .put(&key(hash), b"other".to_vec().into())
        .await
        .expect("uploaded");
    let (_dir, root) = directory();
    let store = Store::open(&root, &endpoint(1, &lookup).await, Some(backed_by(&bucket)))
        .await
        .expect("a store");
    let held = store.hold(hash, []).await;
    assert!(
        matches!(held, Err(Error::Mismatch { hash: named, .. }) if named == hash),
        "{held:?}"
    );
    assert!(!store.has(hash).await.expect("the blob's status"));
    ProtocolHandler::shutdown(&store).await;
}

// A store uploads at its start what its tags reach and the bucket lacks: the bucket the store
// is reopened over holds the content it tagged before it had one.
#[tokio::test(flavor = "multi_thread")]
async fn a_store_uploads_at_its_start_what_the_bucket_lacks() {
    let lookup = MemoryLookup::new();
    let endpoint = endpoint(1, &lookup).await;
    let (content, blobs) = sequence(&[b"one".to_vec(), b"two".to_vec()]);
    let (_dir, root) = directory();
    let store = Store::open(&root, &endpoint, None).await.expect("a store");
    let held = add(&store, &blobs, content.hash).await;
    store.tag(&KEPT, [content]).await.expect("tagged");
    drop(held);
    ProtocolHandler::shutdown(&store).await;
    drop(store);

    let bucket = Arc::new(InMemory::new());
    let store = Store::open(&root, &endpoint, Some(backed_by(&bucket)))
        .await
        .expect("the store again");
    uploaded(&bucket, blobs.iter().map(|(hash, _)| *hash)).await;
    ProtocolHandler::shutdown(&store).await;
}

/// A bucket in memory whose first `failures` writes fail as a bucket out of reach does.
#[derive(Debug)]
struct Flaky {
    inner: Arc<InMemory>,
    failures: AtomicU32,
}

impl fmt::Display for Flaky {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Flaky")
    }
}

impl Flaky {
    /// Fails the write while failures remain.
    fn fail(&self) -> object_store::Result<()> {
        let left = self.failures.load(Ordering::SeqCst);
        if left == 0 {
            return Ok(());
        }
        self.failures.store(left - 1, Ordering::SeqCst);
        Err(object_store::Error::Generic {
            store: "Flaky",
            source: "unreachable".into(),
        })
    }
}

#[async_trait::async_trait]
impl ObjectStore for Flaky {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        opts: PutOptions,
    ) -> object_store::Result<PutResult> {
        self.fail()?;
        self.inner.put_opts(location, payload, opts).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        opts: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.fail()?;
        self.inner.put_multipart_opts(location, opts).await
    }

    async fn get_opts(
        &self,
        location: &Path,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        self.inner.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<Path>>,
    ) -> BoxStream<'static, object_store::Result<Path>> {
        self.inner.delete_stream(locations)
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &Path,
        to: &Path,
        options: CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

// A content whose upload fails while the bucket is out of reach is uploaded once it answers,
// by the store itself and without a restart.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_upload_is_tried_again() {
    let lookup = MemoryLookup::new();
    let inner = Arc::new(InMemory::new());
    let bucket = Arc::new(Flaky {
        inner: inner.clone(),
        failures: AtomicU32::new(2),
    });
    let (_dir, root) = directory();
    let store = Store::open(&root, &endpoint(1, &lookup).await, Some(backed_by(&bucket)))
        .await
        .expect("a store");
    let held = store.add_slice(b"kept").temp_tag().await.expect("a blob");
    store.tag(&KEPT, [held.hash()]).await.expect("tagged");
    uploaded(&inner, [held.hash()]).await;
    ProtocolHandler::shutdown(&store).await;
}

// A store whose bucket refuses its first upload answers an observation of a blob it holds, a
// peer's and its own, only once the bucket holds the blob.
#[tokio::test(flavor = "multi_thread")]
async fn a_blob_is_seen_held_once_the_bucket_holds_it() {
    let lookup = MemoryLookup::new();
    let inner = Arc::new(InMemory::new());
    let bucket = Arc::new(Flaky {
        inner: inner.clone(),
        failures: AtomicU32::new(1),
    });
    let (_dir, root) = directory();
    let host = endpoint(1, &lookup).await;
    let store = Store::open(&root, &host, Some(backed_by(&bucket)))
        .await
        .expect("a store");
    let router = Router::builder(host.clone())
        .accept(object::ALPN, store.clone())
        .spawn();
    let peer = Store::memory(&endpoint(2, &lookup).await);
    let held = store.add_slice(b"kept").temp_tag().await.expect("a blob");
    let hash = held.hash();
    store.tag(&KEPT, [hash]).await.expect("tagged");
    let in_bucket = async |observed: object::Result<()>| {
        observed.expect("the observation");
        inner.head(&key(hash)).await.is_ok()
    };
    let seen = async {
        tokio::join!(
            async { in_bucket(peer.await_completion(hash, host.id()).await).await },
            async { in_bucket(store.await_completion(hash, host.id()).await).await },
        )
    };
    let seen = tokio::time::timeout(Duration::from_secs(30), seen)
        .await
        .expect("the bucket holds the blob");
    assert_eq!(seen, (true, true));
    router.shutdown().await.expect("the router stops");
}
