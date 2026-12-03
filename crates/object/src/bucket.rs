//! [`Bucket`], the object storage that backs an on-disk store, holding every blob the store
//! keeps under its hash, and [`Backing`], the store's uploads to it and reads through to it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::str::FromStr as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBackoff, ExponentialBuilder};
use bytes::Bytes;
use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use identity::Report;
use iroh_blobs::api::TempTag;
use iroh_blobs::hashseq::HashSeq;
use iroh_blobs::protocol::GetRequest;
use iroh_blobs::{Hash, HashAndFormat};
use object_store::client::{ClientOptions, HttpClient, HttpConnector};
use object_store::gcp::GoogleCloudStorageBuilder;
use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreExt as _, ObjectStoreScheme, PutMode, WriteMultipart};
use tokio::io::AsyncReadExt as _;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::Instant;
use tracing::{debug, warn};
use url::Url;

use crate::cache::{Cache, Disk};
use crate::error::{Error, Result};
use crate::kept;

/// The prefix of a blob's key: `blobs/<hash>`, the hash in hex.
const BLOBS: &str = "blobs";

/// The bytes of one part of an upload: a multiple of 256 KiB, as Cloud Storage requires of every
/// part but the last, and above the 5 MiB its multipart uploads require. A blob of one part is
/// written by one request.
const PART: usize = 8 << 20;

/// The parts of one upload sent at once.
const PARTS: usize = 4;

/// The blobs uploaded or restored at once.
const BLOBS_AT_ONCE: usize = 8;

/// The wait before a failed upload or reconcile is tried again the first time; each failure
/// after doubles it, up to [`LONGEST`].
const FIRST: Duration = Duration::from_secs(1);

/// The longest wait before a failed upload or reconcile is tried again.
const LONGEST: Duration = Duration::from_hours(1);

/// How long Cloud Storage's client waits to connect, and for each read of an answer; a transfer
/// has no bound as a whole, so a blob of any size streams.
const CONNECT: Duration = Duration::from_secs(15);
const READ: Duration = Duration::from_secs(60);

/// Cloud Storage's HTTP client, and the metadata server's: rustls on ring with the Mozilla roots,
/// bounded per connection and per read.
#[derive(Debug)]
struct Connector;

impl HttpConnector for Connector {
    fn connect(&self, _: &ClientOptions) -> object_store::Result<HttpClient> {
        let roots =
            rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("ring supports rustls' default protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
        let client = reqwest::Client::builder()
            .tls_backend_preconfigured(tls)
            .connect_timeout(CONNECT)
            .read_timeout(READ)
            .build()
            .map_err(|source| object_store::Error::Generic {
                store: "GCS",
                source: source.into(),
            })?;
        Ok(HttpClient::new(client))
    }
}

/// The bucket that backs an on-disk store: the object storage that holds every blob the store
/// keeps, of which the store's disk is a cache, and the free space the store keeps on that disk,
/// under which it evicts blobs the bucket holds.
#[derive(Debug, Clone)]
pub struct Bucket {
    store: Arc<dyn ObjectStore>,
    min_free: u64,
}

impl Bucket {
    /// The free space a store keeps by default: 5 GiB.
    pub const MIN_FREE: u64 = 5 << 30;

    /// Returns the bucket `store`, keeping [`Bucket::MIN_FREE`] free.
    #[must_use]
    pub fn new(store: Arc<dyn ObjectStore>) -> Bucket {
        Bucket {
            store,
            min_free: Bucket::MIN_FREE,
        }
    }

    /// Returns the bucket `url` names: `gs://<bucket>`, Cloud Storage's, authenticated as the
    /// instance's service account by the metadata server, keeping [`Bucket::MIN_FREE`] free.
    ///
    /// # Errors
    ///
    /// - [`Error::Scheme`] for a URL of another scheme, or with a path.
    /// - [`Error::Bucket`] if the client cannot be built.
    pub fn open(url: &Url) -> Result<Bucket> {
        let refused = || Error::Scheme { url: url.clone() };
        let (scheme, path) = ObjectStoreScheme::parse(url).map_err(|_| refused())?;
        let bucket = url.host_str().ok_or_else(refused)?;
        if scheme != ObjectStoreScheme::GoogleCloudStorage || !path.as_ref().is_empty() {
            return Err(refused());
        }
        let store = GoogleCloudStorageBuilder::new()
            .with_bucket_name(bucket)
            .with_http_connector(Connector)
            .build()?;
        Ok(Bucket::new(Arc::new(store)))
    }

    /// Returns the bucket keeping `min_free` bytes free on the store's disk, as nix.conf's
    /// `min-free` does.
    #[must_use]
    pub fn with_min_free(self, min_free: u64) -> Bucket {
        Bucket { min_free, ..self }
    }
}

/// A store's side of its bucket, which holds every blob the store keeps, each under `blobs/<hash>`.
///
/// What the store keeps, each hash sequence with every blob it lists, is uploaded: all of it the
/// bucket lacks at the store's start ([`Uploader`]), each content as it is tagged, and each blob
/// as a fetch writes it. A blob the store lacks is restored from the bucket, once the disk has
/// room for it, and kept only if its BLAKE3 is its key. Nothing is deleted: the bucket only
/// grows. Writes are create-only; an object already there is written.
#[derive(Debug, Clone)]
pub(crate) struct Backing {
    bucket: Arc<dyn ObjectStore>,
    blobs: iroh_blobs::api::Store,
    /// The store's disk, on which a restore waits for room.
    cache: Cache,
    /// The blobs the bucket holds, as its listing and the uploads since show them.
    present: Arc<Mutex<BTreeSet<Hash>>>,
    /// The content to upload, tagged or fetched whole.
    kept: UnboundedSender<HashAndFormat>,
}

/// The task that reconciles the bucket at the store's start and uploads what [`Backing::keep`]
/// is given.
#[derive(Debug)]
pub(crate) struct Uploader {
    backing: Backing,
    kept: UnboundedReceiver<HashAndFormat>,
}

impl Backing {
    /// Returns `bucket` backing `blobs`, the store on `disk`, and its task.
    pub(crate) fn new(
        bucket: Bucket,
        blobs: &iroh_blobs::api::Store,
        disk: Disk,
    ) -> (Backing, Uploader) {
        let (sender, kept) = unbounded_channel();
        let backing = Backing {
            bucket: bucket.store,
            blobs: blobs.clone(),
            cache: Cache::new(disk, bucket.min_free),
            present: Arc::default(),
            kept: sender,
        };
        let uploader = Uploader {
            backing: backing.clone(),
            kept,
        };
        (backing, uploader)
    }

    /// Uploads what the bucket lacks of `content`, once the store holds it, on the uploader's
    /// task.
    pub(crate) fn keep(&self, content: HashAndFormat) {
        // The uploader ends only as the store closes, which uploads nothing after.
        self.kept.send(content).ok();
    }

    /// Returns the store's disk.
    pub(crate) fn cache(&self) -> &Cache {
        &self.cache
    }

    /// Returns the cache and the set of the blobs the bucket holds, which the collector's
    /// protection reads.
    pub(crate) fn protection(&self) -> (Cache, Arc<Mutex<BTreeSet<Hash>>>) {
        (self.cache.clone(), self.present.clone())
    }

    /// Returns whether the bucket is known to hold the blob `hash`: listed at the store's start,
    /// or uploaded or restored since.
    pub(crate) fn uploaded(&self, hash: Hash) -> bool {
        self.present().contains(&hash)
    }

    /// Holds the blob `hash` by a temporary tag, restored from the bucket when the store lacks
    /// it whole and the bucket holds it, and records its read.
    ///
    /// # Errors
    ///
    /// As [`Backing::restore`].
    pub(crate) async fn hold(&self, hash: Hash) -> Result<TempTag> {
        let held = self.blobs.tags().temp_tag(HashAndFormat::raw(hash)).await?;
        self.restore(hash).await?;
        self.cache.read(hash);
        Ok(held)
    }

    /// Holds the blobs `request` asks for, as [`Backing::hold`] does, and returns the temporary
    /// tags that hold them; a failure is logged at `warn`, and the request is served what the
    /// store holds.
    pub(crate) async fn hold_requested(&self, request: &GetRequest) -> Vec<TempTag> {
        let mut held = Vec::new();
        let restored = async {
            held.push(self.hold(request.hash).await?);
            if request.ranges.is_blob() || !self.complete(request.hash).await? {
                return Ok(());
            }
            let sequence = self.sequence(request.hash).await?;
            let mut listed = Vec::new();
            for (offset, _) in request.ranges.iter_non_empty_infinite() {
                let Some(index) = offset.checked_sub(1) else {
                    continue;
                };
                let blob = usize::try_from(index)
                    .ok()
                    .and_then(|index| sequence.get(index));
                let Some(blob) = blob else {
                    break;
                };
                listed.push(blob);
            }
            held.extend(self.hold_all(listed).await?);
            Ok::<_, Error>(())
        };
        if let Err(error) = restored.await {
            warn!(content = %request.hash, error = %Report::new(&error), "failed to restore");
        }
        held
    }

    /// Holds each of `hashes` as [`Backing::hold_requested`] does.
    pub(crate) async fn hold_many(&self, hashes: impl IntoIterator<Item = Hash>) -> Vec<TempTag> {
        match self.hold_all(hashes).await {
            Ok(held) => held,
            Err(error) => {
                warn!(error = %Report::new(&error), "failed to restore");
                Vec::new()
            }
        }
    }

    /// Holds each of `hashes` as [`Backing::hold`] does, [`BLOBS_AT_ONCE`] at a time.
    async fn hold_all(&self, hashes: impl IntoIterator<Item = Hash>) -> Result<Vec<TempTag>> {
        stream::iter(hashes)
            .map(|hash| self.hold(hash))
            .buffer_unordered(BLOBS_AT_ONCE)
            .try_collect()
            .await
    }

    /// Restores the blob `hash` from the bucket when the store lacks it whole and the bucket
    /// holds it, once the disk has room for it.
    ///
    /// The object streams into the store, which hashes it as it imports it; the import is held
    /// only if its BLAKE3 is `hash`, and otherwise left to the collector.
    ///
    /// # Errors
    ///
    /// - [`Error::Bucket`] if the bucket fails.
    /// - [`Error::Full`] if the object cannot fit on the disk.
    /// - [`Error::Mismatch`] if the object's BLAKE3 is not `hash`.
    /// - [`Error::Store`] or [`Error::Disk`] if the store or its disk fails.
    pub(crate) async fn restore(&self, hash: Hash) -> Result<()> {
        if self.complete(hash).await? {
            return Ok(());
        }
        let got = match self.bucket.get(&key(hash)).await {
            Ok(got) => got,
            Err(object_store::Error::NotFound { .. }) => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let needed = got.meta.size;
        let _room = self.cache.room(hash, needed).await?;
        let stream = got.into_stream().map_err(io::Error::other);
        let imported = self.blobs.add_stream(stream).await.temp_tag().await?;
        if imported.hash() != hash {
            return Err(Error::Mismatch {
                hash,
                found: imported.hash(),
            });
        }
        debug!(%hash, bytes = needed, "restored");
        self.present().insert(hash);
        Ok(())
    }

    /// Uploads what the bucket lacks of `content` that the store holds whole.
    async fn upload_content(&self, content: HashAndFormat) -> Result<()> {
        let mut blobs = vec![content.hash];
        if content.format.is_hash_seq() && self.complete(content.hash).await? {
            blobs.extend(self.sequence(content.hash).await?);
        }
        self.upload_all(blobs).await
    }

    /// Uploads each of `hashes` the bucket lacks and the store holds whole, [`BLOBS_AT_ONCE`] at
    /// a time.
    async fn upload_all(&self, hashes: impl IntoIterator<Item = Hash>) -> Result<()> {
        let absent: Vec<Hash> = {
            let present = self.present();
            let hashes = hashes.into_iter();
            hashes.filter(|hash| !present.contains(hash)).collect()
        };
        stream::iter(absent)
            .map(|hash| self.upload(hash))
            .buffer_unordered(BLOBS_AT_ONCE)
            .try_collect()
            .await
    }

    /// Uploads the blob `hash` if the store holds it whole and the bucket is not known to: in
    /// one create-only request when it fits one [`PART`], and otherwise, unless the bucket holds
    /// it, in parts, [`PARTS`] at once. The collector may drop the blob once it is uploaded.
    ///
    /// object_store's multipart upload has no create-only mode, so a blob of more than one part
    /// that another store host uploads at once is written twice, with the same bytes.
    ///
    /// # Errors
    ///
    /// - [`Error::Bucket`] if the bucket fails.
    /// - [`Error::Store`] if the store fails.
    pub(crate) async fn upload(&self, hash: Hash) -> Result<()> {
        if self.uploaded(hash) || !self.complete(hash).await? {
            return Ok(());
        }
        let _uploading = self.cache.uploading();
        let key = key(hash);
        let mut reader = self.blobs.reader(hash);
        let first = part(&mut reader).await?;
        if first.len() < PART {
            let put = self
                .bucket
                .put_opts(&key, first.into(), PutMode::Create.into())
                .await;
            match put {
                Ok(_) | Err(object_store::Error::AlreadyExists { .. }) => {}
                Err(error) => return Err(error.into()),
            }
        } else {
            match self.bucket.head(&key).await {
                Ok(_) => {
                    self.present().insert(hash);
                    return Ok(());
                }
                Err(object_store::Error::NotFound { .. }) => {}
                Err(error) => return Err(error.into()),
            }
            let upload = self.bucket.put_multipart(&key).await?;
            let mut upload = WriteMultipart::new_with_chunk_size(upload, PART);
            let mut next = first;
            let written = async {
                while !next.is_empty() {
                    upload.wait_for_capacity(PARTS).await?;
                    upload.put(next);
                    next = part(&mut reader).await?;
                }
                Ok::<_, Error>(())
            }
            .await;
            match written {
                Ok(()) => upload.finish().await.map(drop)?,
                Err(error) => {
                    // The upload's own failure is the one returned; an abort that fails leaves
                    // parts the bucket's lifecycle removes.
                    upload.abort().await.ok();
                    return Err(error);
                }
            }
        }
        debug!(%hash, "uploaded");
        self.present().insert(hash);
        Ok(())
    }

    /// Lists the bucket's blobs as the set of what it holds, and uploads what the store keeps
    /// and the bucket lacks. Nothing is deleted.
    async fn reconcile(&self) -> Result<()> {
        let listed: BTreeSet<Hash> = self
            .bucket
            .list(Some(&Path::from(BLOBS)))
            .map_ok(|meta| {
                let name = meta.location.filename().unwrap_or_default();
                Hash::from_str(name).ok()
            })
            .try_filter_map(|hash| async move { Ok(hash) })
            .try_collect()
            .await?;
        self.present().extend(listed);
        let contents = kept::contents(&self.blobs).await?;
        let reached = kept::reach(&self.blobs, &contents).await?;
        self.upload_all(reached).await
    }

    /// Returns whether the store holds the blob `hash` whole.
    async fn complete(&self, hash: Hash) -> Result<bool> {
        kept::complete(&self.blobs, hash).await
    }

    /// Returns the hash sequence the store holds at `hash`.
    async fn sequence(&self, hash: Hash) -> Result<HashSeq> {
        kept::sequence(&self.blobs, hash).await
    }

    /// Returns the set of the blobs the bucket holds.
    fn present(&self) -> std::sync::MutexGuard<'_, BTreeSet<Hash>> {
        self.present
            .lock()
            .expect("no thread panics holding the bucket's set")
    }
}

/// What the uploader has yet to do: reconcile the bucket, or upload a content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Pending {
    /// List the bucket and upload what the store's tags reach and it lacks.
    Reconcile,
    /// Upload what the bucket lacks of the content.
    Content(HashAndFormat),
}

impl fmt::Display for Pending {
    /// Writes `reconcile`, or the content's hash.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Pending::Reconcile => f.write_str("reconcile"),
            Pending::Content(content) => write!(f, "{}", content.hash),
        }
    }
}

/// A pending task's retry: when it is due, and the waits after its next failures.
#[derive(Debug)]
struct Retry {
    due: Instant,
    waits: ExponentialBackoff,
}

impl Uploader {
    /// Reconciles the bucket, then uploads each content [`Backing::keep`] is given, until the
    /// store closes.
    ///
    /// A transient failure is tried again after a wait from [`FIRST`], doubling up to
    /// [`LONGEST`]: logged at `debug`, and at `warn`, naming what fails, once the wait is the
    /// longest. Any other failure is logged at `warn` and left to the reconcile at the store's
    /// next start. The tasks waiting to be tried again are held in memory alone.
    pub(crate) async fn run(mut self) {
        let mut pending = BTreeMap::new();
        self.attempt(Pending::Reconcile, &mut pending).await;
        loop {
            let due = pending.values().map(|retry: &Retry| retry.due).min();
            tokio::select! {
                content = self.kept.recv() => {
                    let Some(content) = content else {
                        return;
                    };
                    pending.remove(&Pending::Content(content));
                    self.attempt(Pending::Content(content), &mut pending).await;
                }
                () = sleep_until(due), if due.is_some() => {
                    let now = Instant::now();
                    let due: Vec<Pending> = (pending.iter())
                        .filter(|(_, retry)| retry.due <= now)
                        .map(|(task, _)| *task)
                        .collect();
                    for task in due {
                        self.attempt(task, &mut pending).await;
                    }
                }
            }
        }
    }

    /// Runs `task`, and on a transient failure holds it in `pending` until its next wait has
    /// passed.
    async fn attempt(&self, task: Pending, pending: &mut BTreeMap<Pending, Retry>) {
        let done = match task {
            Pending::Reconcile => self.backing.reconcile().await,
            Pending::Content(content) => self.backing.upload_content(content).await,
        };
        let Err(error) = done else {
            pending.remove(&task);
            return;
        };
        if !error.is_transient() {
            pending.remove(&task);
            warn!(%task, error = %Report::new(&error), "failed to upload");
            return;
        }
        let retry = pending.entry(task).or_insert_with(|| Retry {
            due: Instant::now(),
            waits: ExponentialBuilder::new()
                .with_min_delay(FIRST)
                .with_max_delay(LONGEST)
                .without_max_times()
                .build(),
        });
        let wait = retry.waits.next().expect("the backoff has no limit");
        retry.due = Instant::now() + wait;
        if wait >= LONGEST {
            warn!(%task, error = %Report::new(&error), ?wait, "uploads keep failing");
        } else {
            debug!(%task, error = %Report::new(&error), ?wait, "failed to upload");
        }
    }
}

/// Sleeps until `due`, forever when `None`.
async fn sleep_until(due: Option<Instant>) {
    match due {
        Some(due) => tokio::time::sleep_until(due).await,
        None => std::future::pending().await,
    }
}

/// Returns the key of the blob `hash`: `blobs/<hash>`, in hex.
fn key(hash: Hash) -> Path {
    Path::from(BLOBS).join(hash.to_hex().as_str())
}

/// Reads the next [`PART`] of `reader`, shorter at its end and empty past it.
async fn part(reader: &mut (impl tokio::io::AsyncRead + Unpin)) -> Result<Bytes> {
    let mut part = Vec::with_capacity(PART);
    let read = reader.take(PART as u64).read_to_end(&mut part).await;
    read.map_err(iroh_blobs::api::Error::from)?;
    Ok(Bytes::from(part))
}

#[cfg(test)]
mod tests {
    use iroh_blobs::store::mem::MemStore;
    use object_store::memory::InMemory;

    use super::*;

    /// Returns `bucket` backing a store in memory, measuring the disk of `dir`.
    fn backing(bucket: &Arc<InMemory>, dir: &tempfile::TempDir) -> (Backing, MemStore) {
        let blobs = MemStore::new();
        let disk = Disk::Fs(dir.path().to_owned());
        let (backing, _) = Backing::new(Bucket::new(bucket.clone()), &blobs, disk);
        (backing, blobs)
    }

    /// Writes `bytes` to `bucket` under the key of their hash, and returns the hash.
    async fn put(bucket: &InMemory, bytes: &'static [u8]) -> Hash {
        let hash = Hash::new(bytes);
        bucket
            .put(&key(hash), Bytes::from_static(bytes).into())
            .await
            .expect("uploaded");
        hash
    }

    /// Returns whether `bucket` holds each of `hashes`.
    async fn holds(bucket: &InMemory, hashes: &[Hash]) -> Vec<bool> {
        let mut held = Vec::new();
        for hash in hashes {
            held.push(bucket.head(&key(*hash)).await.is_ok());
        }
        held
    }

    // A reconcile uploads what the store's tags reach and the bucket lacks, a hash sequence's
    // blobs among them, and deletes nothing, also what no tag reaches.
    #[tokio::test]
    async fn reconcile_uploads_what_tags_reach_and_deletes_nothing() {
        let (bucket, dir) = (
            Arc::new(InMemory::new()),
            tempfile::tempdir().expect("a dir"),
        );
        let (backing, blobs) = backing(&bucket, &dir);
        let (tagged, unreached) = (
            put(&bucket, b"tagged").await,
            put(&bucket, b"unreached").await,
        );
        blobs.add_slice(b"tagged").with_tag().await.expect("tagged");
        let local = blobs.add_slice(b"local").with_tag().await.expect("tagged");
        let listed = blobs.add_slice(b"listed").temp_tag().await.expect("a blob");
        let sequence: HashSeq = [listed.hash()].into_iter().collect();
        let sequence = blobs
            .add_bytes_with_opts((sequence.into_inner(), iroh_blobs::BlobFormat::HashSeq))
            .with_tag()
            .await
            .expect("tagged");
        backing.reconcile().await.expect("reconciled");
        assert_eq!(
            holds(
                &bucket,
                &[tagged, local.hash, sequence.hash, listed.hash(), unreached]
            )
            .await,
            [true; 5]
        );
    }
}
