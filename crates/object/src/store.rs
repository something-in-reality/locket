//! [`Store`], an iroh-blobs store with what a host adds to one.

use std::collections::BTreeSet;
use std::io;
use std::ops::Deref;
use std::path::Path;
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt as _;
use futures_util::future::try_join_all;
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh::{Endpoint, EndpointId};
use iroh_blobs::api::TempTag;
use iroh_blobs::api::blobs::Bitfield;
use iroh_blobs::api::downloader::{DownloadProgressItem, Downloader};
use iroh_blobs::api::remote::{LocalInfo, Remote};
use iroh_blobs::hashseq::HashSeq;
use iroh_blobs::protocol::ObserveRequest;
use iroh_blobs::protocol::{ChunkRanges, ChunkRangesExt as _, ChunkRangesSeq, GetRequest};
use iroh_blobs::store::GcConfig;
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::store::fs::options::Options;
use iroh_blobs::store::mem::MemStore;
use iroh_blobs::{ALPN, BlobFormat, BlobsProtocol, Hash, HashAndFormat};
use tokio::task::JoinSet;
use tracing::debug;

use crate::bucket::{Backing, Bucket, Uploader};
use crate::cache::{self, Disk, Protection};
use crate::error::{Error, Result};
use crate::kept::{self, Record};
use crate::prefix::Prefix;
use crate::serving::Serving;

/// How often an on-disk store without a bucket collects what it no longer keeps.
const COLLECT: Duration = Duration::from_hours(1);

/// How often an on-disk store with a bucket collects: what it no longer keeps, and, while free
/// space is under [`Bucket::min_free`], blobs the bucket holds. A fetch waiting for room waits for
/// a pass.
const PASS: Duration = Duration::from_secs(5);

/// The blobs a fetch uploads at once.
const UPLOADS: usize = 8;

/// How long [`Store::await_completion`] waits between dials of a peer whose connection was lost.
const REDIAL: Duration = Duration::from_secs(1);

/// A blob store on a host's endpoint, and the iroh-blobs protocol that serves it there.
///
/// [`Store::open`] opens one on disk, [`Store::memory`] in memory. The store dereferences to
/// [`iroh_blobs::api::Store`], so blobs are added, read, exported and held through iroh-blobs'
/// API. The store adds:
///
/// - [`Store::fetch`], which makes the store keep content from providers, and [`Store::hold`],
///   which holds it on the disk for a reader;
/// - [`Store::tag`], which makes exactly the given content one consumer's, under its [`Prefix`],
///   and [`Store::tagged`], which returns it;
/// - [`Store::await_completion`], which returns once a peer holds content;
/// - a [`Bucket`], given to [`Store::open`]: the object storage that backs the store, holding
///   every blob it keeps, of which the store's disk is a cache, as the crate's documentation
///   states.
///
/// Content is a blob or a hash sequence, as iroh-blobs names it: a [`struct@Hash`] is a blob, and
/// a [`HashAndFormat`] of [`BlobFormat::HashSeq`] is the sequence and every blob it lists. A
/// reader holds what it reads by [`Store::hold`], or by a temporary tag of content it added.
///
/// The store serves what it holds to every endpoint its endpoint admits and refuses every push,
/// so blobs enter only by its own additions and [`Store::fetch`]. Router shutdown ends the requests
/// being served, then flushes the store to disk and closes it.
///
/// # Examples
///
/// One store publishes a file, and another keeps it under its own tags and exports it:
///
/// ```no_run
/// use iroh::protocol::Router;
/// use iroh::{Endpoint, EndpointId};
/// use object::{Prefix, Store};
///
/// const MODELS: Prefix = Prefix::from_static("model");
///
/// # async fn publish(endpoint: Endpoint) -> object::Result<()> {
/// let store = Store::open("/var/lib/models/blobs", &endpoint, None).await?;
/// let router = Router::builder(endpoint).accept(object::ALPN, store.clone()).spawn();
/// let held = store.add_path("/srv/model.bin").temp_tag().await?;
/// store.tag(&MODELS, [held.hash()]).await?;
/// # Ok(())
/// # }
///
/// # async fn keep(endpoint: Endpoint, model: iroh_blobs::Hash, publisher: EndpointId) -> object::Result<()> {
/// let store = Store::open("/var/lib/models/blobs", &endpoint, None).await?;
/// store.tag(&MODELS, [model]).await?;
/// store.fetch(model, [publisher]).await?;
/// let _held = store.hold(model, [publisher]).await?;
/// store.export(model, "/srv/model.bin").await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Store {
    protocol: BlobsProtocol,
    /// The requests `protocol` serves.
    serving: Serving,
    /// The endpoint the store is served on and dials from.
    endpoint: Endpoint,
    /// iroh-blobs' downloader over the store and the endpoint.
    downloader: Downloader,
    /// The disk of an on-disk store, which bounds what a fetch writes.
    disk: Option<Disk>,
    /// The bucket backing an on-disk store, when it has one.
    backing: Option<Backing>,
    /// What the collector of an on-disk store reads, until the store closes or its last handle
    /// drops.
    protection: Arc<Mutex<Option<Protection>>>,
}

impl Store {
    /// Opens or creates the store in `dir`, served on and dialling from `endpoint`, backed by
    /// `bucket` when given, of which its disk is then a cache.
    ///
    /// The collector takes every blob that no consumer keeps and no temporary tag holds, hourly;
    /// with a bucket, every [`PASS`], also blobs the bucket holds, least recently read first,
    /// while free space is under [`Bucket::min_free`]. A store with a bucket reconciles it at
    /// once, uploads content as it is tagged or fetched, and reads through to it for what it
    /// lacks of content fetched or asked of it.
    ///
    /// # Errors
    ///
    /// [`Error::Store`] if the store cannot be opened.
    pub async fn open(
        dir: impl AsRef<Path>,
        endpoint: &Endpoint,
        bucket: Option<Bucket>,
    ) -> Result<Store> {
        let dir = dir.as_ref();
        let interval = if bucket.is_some() { PASS } else { COLLECT };
        let disk = Disk::Fs(dir.to_owned());
        Store::open_with(dir, interval, disk, endpoint, bucket).await
    }

    /// Opens the store in `dir` on `disk`, collecting every `interval`, backed by `bucket`.
    async fn open_with(
        dir: &Path,
        interval: Duration,
        disk: Disk,
        endpoint: &Endpoint,
        bucket: Option<Bucket>,
    ) -> Result<Store> {
        let protection = Arc::new(Mutex::new(None));
        let mut options = Options::new(dir);
        options.gc = Some(GcConfig {
            interval,
            add_protected: Some(cache::protect(Arc::downgrade(&protection))),
        });
        let blobs = FsStore::load_with_opts(dir.join("blobs.db"), options)
            .await
            .map_err(iroh_blobs::api::Error::other)?;
        let backing = bucket.map(|bucket| Backing::new(bucket, &blobs, disk.clone()));
        let parts = backing.as_ref().map(|(backing, _)| backing.protection());
        *protection
            .lock()
            .expect("no thread panics holding the protection") =
            Some(Protection::new(&blobs, parts));
        let mut store = Store::new(&blobs, endpoint, Some(disk), backing);
        store.protection = protection;
        Ok(store)
    }

    /// Returns a store in memory, served on and dialling from `endpoint`.
    ///
    /// It has no collector: content stays until the store drops.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime.
    #[must_use]
    pub fn memory(endpoint: &Endpoint) -> Store {
        Store::new(&MemStore::new(), endpoint, None, None)
    }

    /// Returns the store over `blobs`, on `endpoint`, backed by `backing` and its task.
    fn new(
        blobs: &iroh_blobs::api::Store,
        endpoint: &Endpoint,
        disk: Option<Disk>,
        backing: Option<(Backing, Uploader)>,
    ) -> Store {
        let (backing, uploader) = backing.unzip();
        let (protocol, serving) = Serving::protocol(blobs, backing.clone());
        if let Some(uploader) = uploader {
            serving.run(uploader.run());
        }
        Store {
            protocol,
            serving,
            endpoint: endpoint.clone(),
            downloader: blobs.downloader(endpoint),
            disk,
            backing,
            protection: Arc::default(),
        }
    }

    /// Makes what the consumer of `prefix` keeps exactly `contents`.
    ///
    /// The consumer's record is replaced in one write, after which the collector takes what the
    /// old record alone kept; other consumers' records stay. A pass of the collector reads the
    /// old record or the new one, after it has marked every temporary tag, so content both keep
    /// stays, and content the new one adds stays if a temporary tag held it until this returned.
    /// A consumer therefore tags content before fetching it, or holds content it adds until it
    /// is tagged. An on-disk store's records persist across a restart. Content newly kept that
    /// the store holds is uploaded to its bucket, after this returns (write-behind).
    ///
    /// # Errors
    ///
    /// - [`Error::Store`] if the store fails.
    /// - [`Error::Record`] if the consumer's record is not one.
    pub async fn tag(
        &self,
        prefix: &Prefix,
        contents: impl IntoIterator<Item = impl Into<HashAndFormat>>,
    ) -> Result<()> {
        let wanted = Record(contents.into_iter().map(Into::into).collect());
        let (held, stale) = kept::read(self, prefix).await?;
        if held != wanted || stale {
            kept::write(self, prefix, &wanted).await?;
        }
        for content in wanted.0.difference(&held.0) {
            self.keep(*content);
        }
        Ok(())
    }

    /// Returns what the consumer of `prefix` keeps.
    ///
    /// # Errors
    ///
    /// - [`Error::Store`] if the store fails.
    /// - [`Error::Record`] if the consumer's record is not one.
    pub async fn tagged(&self, prefix: &Prefix) -> Result<BTreeSet<HashAndFormat>> {
        Ok(kept::read(self, prefix).await?.0.0)
    }

    /// Makes the store keep `content`: for a caller that only keeps the bytes; a caller that
    /// reads them calls [`Store::hold`].
    ///
    /// What the store lacks comes from `providers` in order, with iroh-blobs' [`Downloader`];
    /// the endpoint's own id is skipped.
    ///
    /// A store without a bucket holds the content on its disk. It fetches the content's
    /// verified sizes first; if the disk lacks room for the rest, the fetch stops before writing
    /// it. The content is held while the fetch runs, and afterwards only by what keeps it.
    ///
    /// A store with a bucket holds the content on its disk or in its bucket. It takes each
    /// blob in turn: one the disk holds is uploaded if the bucket lacks it, one the bucket
    /// holds is left there, a hash sequence restored to read what it lists, and any other is
    /// fetched from `providers` once the disk has room for it, then uploaded. A blob is held
    /// until it is uploaded, so the collector may evict the blobs before it while the next is
    /// fetched, and content larger than the disk flows through it. The fetch returns once every
    /// blob is in the bucket. No request is open while it waits for room: iroh-blobs'
    /// connection pool closes an idle connection and dials the provider again for the next blob.
    ///
    /// # Errors
    ///
    /// - [`Error::Full`] if the disk lacks room, with a bucket only for a blob that cannot fit
    ///   above [`Bucket::min_free`].
    /// - [`Error::NoProvider`] if `providers` names none but this endpoint and the store lacks
    ///   content.
    /// - [`Error::Unserved`] if no provider serves any of it.
    /// - [`Error::Fetch`] if no provider serves the rest of a fetch begun.
    /// - [`Error::Bucket`] if the bucket fails.
    /// - [`Error::Timeout`] or [`Error::Mismatch`] if a read through to the bucket fails and
    ///   `providers` names none but this endpoint.
    /// - [`Error::Store`] if the store fails.
    pub async fn fetch(
        &self,
        content: impl Into<HashAndFormat>,
        providers: impl IntoIterator<Item = EndpointId>,
    ) -> Result<()> {
        let content = content.into();
        let providers = self.providers(providers);
        match &self.backing {
            Some(backing) => {
                self.fetch_through(backing, content, &providers, false)
                    .await
            }
            None => {
                let _held = self.tags().temp_tag(content).await?;
                self.fetch_here(content, &providers).await
            }
        }
    }

    /// Holds `content` whole on the store's disk until the returned temporary tag drops: for a
    /// caller that reads the bytes; a caller that only keeps them calls [`Store::fetch`].
    ///
    /// What the disk lacks is read through from the bucket, verified by its BLAKE3, a bucket
    /// that fails logged at `debug`, and the rest fetched from `providers` as [`Store::fetch`] does.
    ///
    /// # Errors
    ///
    /// As [`Store::fetch`]; [`Error::Full`] also if the disk lacks room for the content whole.
    pub async fn hold(
        &self,
        content: impl Into<HashAndFormat>,
        providers: impl IntoIterator<Item = EndpointId>,
    ) -> Result<TempTag> {
        let content = content.into();
        let providers = self.providers(providers);
        let held = self.tags().temp_tag(content).await?;
        match &self.backing {
            Some(backing) => {
                self.fetch_through(backing, content, &providers, true)
                    .await?;
            }
            None => self.fetch_here(content, &providers).await?,
        }
        Ok(held)
    }

    /// Returns `providers` but the endpoint's own id.
    fn providers(&self, providers: impl IntoIterator<Item = EndpointId>) -> Vec<EndpointId> {
        let own = self.endpoint.id();
        let providers = providers.into_iter().filter(|provider| *provider != own);
        providers.collect()
    }

    /// Fetches what a store without a bucket lacks of `content`, held by the caller, from
    /// `providers`, as [`Store::fetch`] states.
    async fn fetch_here(&self, content: HashAndFormat, providers: &[EndpointId]) -> Result<()> {
        if self.local(content).await?.is_complete() {
            return Ok(());
        }
        if providers.is_empty() {
            return Err(Error::NoProvider { content });
        }
        self.download(content, sizes(content), providers).await?;
        let local = self.local(content).await?.local_bytes();
        let needed = self.size(content).await?.saturating_sub(local);
        let available = self.available()?;
        if needed > available {
            return Err(Error::Full {
                content,
                needed,
                available,
            });
        }
        self.download(content, GetRequest::from(content), providers)
            .await
    }

    /// Fetches `content` blob by blob through the disk of a store backed by `backing`, as
    /// [`Store::fetch`] states, restoring what the bucket holds when `here`, as
    /// [`Store::hold`] does.
    async fn fetch_through(
        &self,
        backing: &Backing,
        content: HashAndFormat,
        providers: &[EndpointId],
        here: bool,
    ) -> Result<()> {
        let mut uploads = JoinSet::new();
        let fetched = async {
            let sequence = content.format.is_hash_seq();
            let blob = (content.hash, here || sequence);
            let root = self.through(backing, content, blob, providers, &mut uploads);
            let _root = root.await?;
            if sequence {
                for blob in self.sequence(content.hash).await? {
                    let blob = (blob, here);
                    let held = self.through(backing, content, blob, providers, &mut uploads);
                    drop(held.await?);
                }
            }
            Ok::<_, Error>(())
        };
        let fetched = fetched.await;
        while let Some(uploaded) = uploads.join_next().await {
            let uploaded = uploaded.expect("an upload does not panic");
            if fetched.is_ok() {
                uploaded?;
            }
        }
        fetched
    }

    /// Holds the blob `blob` of `content` on the disk or in the bucket of `backing`: held where
    /// the disk holds it, left in the bucket where it holds it unless `restore`, which restores
    /// it and records its read, and otherwise fetched from `providers` once the disk has room for
    /// it, and uploaded on `uploads`, which holds it until it is uploaded. Returns the temporary
    /// tag that holds it; with no provider, a restore's failure is the error.
    async fn through(
        &self,
        backing: &Backing,
        content: HashAndFormat,
        (blob, restore): (Hash, bool),
        providers: &[EndpointId],
        uploads: &mut JoinSet<Result<()>>,
    ) -> Result<TempTag> {
        let held = self.tags().temp_tag(HashAndFormat::raw(blob)).await?;
        let here = kept::complete(self, blob).await?;
        if !here && !restore && backing.uploaded(blob) {
            return Ok(held);
        }
        let unrestored = match backing.restore(blob).await {
            Ok(()) if restore => {
                backing.cache().read(blob);
                None
            }
            Ok(()) => None,
            Err(error @ Error::Full { .. }) => return Err(error),
            Err(error) => {
                debug!(%blob, error = %identity::Report::new(&error), "failed to restore");
                Some(error)
            }
        };
        if !here && !kept::complete(self, blob).await? {
            if providers.is_empty() {
                return Err(unrestored.unwrap_or(Error::NoProvider { content }));
            }
            let raw = HashAndFormat::raw(blob);
            self.download(content, sizes(raw), providers).await?;
            let local = self.local(raw).await?.local_bytes();
            let needed = self.size(raw).await?.saturating_sub(local);
            let room = loop {
                tokio::select! {
                    room = backing.cache().room(blob, needed) => break room?,
                    Some(uploaded) = uploads.join_next() => {
                        uploaded.expect("an upload does not panic")?;
                    }
                }
            };
            self.download(content, GetRequest::blob(blob), providers)
                .await?;
            drop(room);
        }
        if !backing.uploaded(blob) {
            while uploads.len() >= UPLOADS {
                if let Some(uploaded) = uploads.join_next().await {
                    uploaded.expect("an upload does not panic")?;
                }
            }
            let (backing, uploading) = (backing.clone(), self.tags().temp_tag(blob).await?);
            uploads.spawn(async move {
                let uploaded = backing.upload(blob).await;
                drop(uploading);
                uploaded
            });
        }
        Ok(held)
    }

    /// Uploads `content` to the store's bucket, when it has one.
    fn keep(&self, content: HashAndFormat) {
        if let Some(backing) = &self.backing {
            backing.keep(content);
        }
    }

    /// Downloads what the store lacks of `request`, for `content` or a part of it, from
    /// `providers` in order and then in order again, logging each failed provider at `debug`.
    ///
    /// A dial fails when iroh-blobs' connection pool's timeout passes, about when QUIC first sends
    /// its packet again, so a dial begun while a provider's process restarts fails; the second
    /// round dials the provider's next process.
    async fn download(
        &self,
        content: HashAndFormat,
        request: GetRequest,
        providers: &[EndpointId],
    ) -> Result<()> {
        let fetch =
            |source: Box<dyn std::error::Error + Send + Sync>| Error::Fetch { content, source };
        let download = self
            .downloader
            .download(request, [providers, providers].concat());
        let mut items = download
            .stream()
            .await
            .map_err(|error| fetch(error.into()))?;
        let (mut served, mut tried, mut failed) = (false, None, 0);
        while let Some(item) = items.next().await {
            match item {
                DownloadProgressItem::TryProvider { .. } => tried = Some(Instant::now()),
                DownloadProgressItem::ProviderFailed { id, .. } => {
                    failed += 1;
                    let elapsed = tried.map(|since| since.elapsed());
                    debug!(provider = %id, ?elapsed, content = %content.hash, "provider failed");
                }
                DownloadProgressItem::Progress(_) | DownloadProgressItem::PartComplete { .. } => {
                    served = true;
                }
                DownloadProgressItem::Error(_) | DownloadProgressItem::DownloadError
                    if !served && failed > 0 =>
                {
                    return Err(Error::Unserved { content });
                }
                DownloadProgressItem::Error(error) => {
                    return Err(fetch(error.into_boxed_dyn_error()));
                }
                DownloadProgressItem::DownloadError => {
                    return Err(fetch("the downloader failed".into()));
                }
            }
        }
        Ok(())
    }

    /// Returns the size of `content` in bytes, a hash sequence's including every blob it lists.
    async fn size(&self, content: HashAndFormat) -> Result<u64> {
        let mut size = self.blobs().observe(content.hash).await?.size();
        if content.format.is_hash_seq() {
            for blob in self.sequence(content.hash).await? {
                size += self.blobs().observe(blob).await?.size();
            }
        }
        Ok(size)
    }

    /// Returns the hash sequence the store holds at `hash`.
    async fn sequence(&self, hash: Hash) -> Result<HashSeq> {
        let sequence = HashSeq::try_from(self.get_bytes(hash).await?);
        Ok(sequence.map_err(iroh_blobs::api::Error::other)?)
    }

    /// Returns once `peer` holds `content` whole, as iroh-blobs' observe request reports it: a
    /// store with a bucket answers an observe request once its bucket holds the blob, so a peer
    /// with a bucket holds the content there, and one without on its disk. `peer` may be this
    /// endpoint's own id, which this store answers by the same rule.
    ///
    /// A hash sequence's hashes are read from this store. The future stays pending while `peer`
    /// lacks a blob; an observation that fails, as one whose connection is lost or whose peer
    /// restarts, closes the connection, dials `peer` again every second and starts over. The
    /// caller bounds the wait.
    ///
    /// # Errors
    ///
    /// - [`Error::Store`] if this store does not hold `content`'s hash sequence, or fails.
    /// - [`Error::Connect`] if `peer` is unreachable at the first dial.
    pub async fn await_completion(
        &self,
        content: impl Into<HashAndFormat>,
        peer: EndpointId,
    ) -> Result<()> {
        let content = content.into();
        let mut blobs = BTreeSet::from([content.hash]);
        if content.format.is_hash_seq() {
            blobs.extend(self.sequence(content.hash).await?);
        }
        if peer == self.endpoint.id() {
            return self.completed(blobs).await;
        }
        let mut connection =
            self.endpoint
                .connect(peer, ALPN)
                .await
                .map_err(|source| Error::Connect {
                    provider: peer,
                    source,
                })?;
        let remote = self.remote();
        loop {
            let observed = blobs
                .iter()
                .map(|blob| held(remote, connection.clone(), *blob));
            let Err(error) = try_join_all(observed).await else {
                return Ok(());
            };
            debug!(%peer, %error, "observation failed");
            connection.close(0u32.into(), b"observation failed");
            connection = self.redial(peer).await;
        }
    }

    /// Returns once this store holds each of `blobs` as a peer observing it sees it: in its
    /// bucket when it has one, and whole on its disk otherwise.
    async fn completed(&self, blobs: BTreeSet<Hash>) -> Result<()> {
        match &self.backing {
            Some(backing) => backing.stored(blobs).await,
            None => {
                for blob in blobs {
                    self.blobs().observe(blob).await_completion().await?;
                }
            }
        }
        Ok(())
    }

    /// Returns a connection to `peer`, dialled every [`REDIAL`] until it answers.
    async fn redial(&self, peer: EndpointId) -> Connection {
        loop {
            match self.endpoint.connect(peer, ALPN).await {
                Ok(connection) => return connection,
                Err(error) => debug!(%peer, %error, "failed to redial"),
            }
            tokio::time::sleep(REDIAL).await;
        }
    }

    /// Returns what the store holds of `content`.
    async fn local(&self, content: HashAndFormat) -> Result<LocalInfo> {
        self.remote()
            .local(content)
            .await
            .map_err(|error| iroh_blobs::api::Error::other(error).into())
    }

    /// Returns the bytes available to this process on the store's disk, `u64::MAX` in memory.
    fn available(&self) -> Result<u64> {
        self.disk.as_ref().map_or(Ok(u64::MAX), Disk::available)
    }
}

impl Deref for Store {
    type Target = iroh_blobs::api::Store;

    /// Returns iroh-blobs' API over the store.
    fn deref(&self) -> &Self::Target {
        &self.protocol
    }
}

/// Returns the request for the verified sizes of `content`: the last chunk of each blob, and a
/// hash sequence whole.
fn sizes(content: HashAndFormat) -> GetRequest {
    let ranges = match content.format {
        BlobFormat::Raw => ChunkRangesSeq::from_ranges([ChunkRanges::last_chunk()]),
        BlobFormat::HashSeq => {
            ChunkRangesSeq::from_ranges_infinite([ChunkRanges::all(), ChunkRanges::last_chunk()])
        }
    };
    GetRequest::new(content.hash, ranges)
}

/// Returns once the peer of `connection` holds the whole blob `hash`.
///
/// The observation's first bitfield is the peer's state; each after is a change to it.
async fn held(remote: &Remote, connection: Connection, hash: Hash) -> io::Result<()> {
    let mut bitfield = Bitfield::empty();
    let mut changes = pin!(remote.observe(connection, ObserveRequest::new(hash)));
    while let Some(change) = changes.next().await {
        bitfield.update(&change?);
        if bitfield.is_complete() {
            return Ok(());
        }
    }
    Err(io::Error::new(
        io::ErrorKind::UnexpectedEof,
        format!("observation of `{hash}` ended before peer held it"),
    ))
}

impl ProtocolHandler for Store {
    /// Serves the store's blobs over `connection`, refusing every push.
    async fn accept(&self, connection: Connection) -> std::result::Result<(), AcceptError> {
        self.serving.accept(&self.protocol, connection).await
    }

    /// Ends the requests being served and the collector's reads, then flushes the store to disk
    /// and closes it.
    async fn shutdown(&self) {
        self.serving.close().await;
        self.protection
            .lock()
            .expect("no thread panics holding the protection")
            .take();
        self.protocol.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use std::fmt;
    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicU64, Ordering};

    use futures_util::stream::BoxStream;
    use object_store::memory::InMemory;
    use object_store::{ObjectStore, ObjectStoreExt as _};

    use iroh::address_lookup::memory::MemoryLookup;
    use iroh::endpoint::presets;
    use iroh::protocol::Router;
    use iroh::{RelayMode, SecretKey};
    use iroh_blobs::api::Tag;
    use iroh_blobs::api::TempTag;
    use iroh_blobs::protocol::{GetRequest, PushRequest};
    use iroh_blobs::store::readonly_mem::ReadonlyMemStore;

    use super::*;

    /// How often a test's store collects.
    const INTERVAL: Duration = Duration::from_millis(50);

    /// Opens the store in `dir`, collecting every [`INTERVAL`].
    async fn open(dir: &Path) -> Store {
        let endpoint = endpoint(1, &MemoryLookup::new()).await;
        let disk = Disk::Fs(dir.to_owned());
        Store::open_with(dir, INTERVAL, disk, &endpoint, None)
            .await
            .expect("a store")
    }

    /// Returns once a pass of `store`'s collector that started after this call has finished: the
    /// second pass's protection follows the first pass's sweep.
    async fn collected(store: &Store) {
        let mut passes = {
            let protection = store.protection.lock().expect("the protection");
            protection
                .as_ref()
                .expect("an open store")
                .passes
                .subscribe()
        };
        let first = *passes.borrow_and_update();
        let two = passes.wait_for(|passes| *passes >= first + 2);
        tokio::time::timeout(Duration::from_secs(30), two)
            .await
            .expect("the collector runs")
            .expect("the store is open");
    }

    /// The prefix the tests tag under.
    const PREFIX: Prefix = Prefix::from_static("kept");

    /// Adds a hash sequence over `blobs` to `store`, and returns it with the hash of every blob
    /// it holds, each held by a temporary tag until the tags drop.
    async fn sequence(
        store: &Store,
        blobs: [&[u8]; 2],
    ) -> (HashAndFormat, Vec<Hash>, Vec<TempTag>) {
        let mut held = Vec::new();
        for blob in blobs {
            held.push(store.add_slice(blob).temp_tag().await.expect("a blob"));
        }
        let sequence: HashSeq = held.iter().map(TempTag::hash).collect();
        let tag = store
            .add_bytes_with_opts((sequence.into_inner(), BlobFormat::HashSeq))
            .temp_tag()
            .await
            .expect("a sequence");
        let hashes = held.iter().chain([&tag]).map(TempTag::hash).collect();
        held.push(tag);
        (HashAndFormat::hash_seq(held[2].hash()), hashes, held)
    }

    /// Returns whether `store` holds each of `hashes`.
    async fn holds(store: &Store, hashes: &[Hash]) -> Vec<bool> {
        let mut held = Vec::new();
        for hash in hashes {
            held.push(store.has(*hash).await.expect("the blob's status"));
        }
        held
    }

    // A store dropped without a shutdown closes: its directory opens again once its runtime has
    // closed its database, as when the process holding it crashes.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_dropped_store_closes() {
        let dir = tempfile::tempdir().expect("a directory");
        drop(open(dir.path()).await);
        let endpoint = endpoint(2, &MemoryLookup::new()).await;
        let reopened = async {
            loop {
                let disk = Disk::Fs(dir.path().to_owned());
                match Store::open_with(dir.path(), INTERVAL, disk, &endpoint, None).await {
                    Ok(store) => return store,
                    Err(_) => tokio::time::sleep(INTERVAL).await,
                }
            }
        };
        let store = tokio::time::timeout(Duration::from_secs(10), reopened)
            .await
            .expect("the dropped store closes");
        ProtocolHandler::shutdown(&store).await;
    }

    // Tags persist across a restart, and once a tagging omits a hash sequence or a blob, the
    // collector takes it whole and spares what stays tagged.
    #[tokio::test(flavor = "multi_thread")]
    async fn collector_takes_what_tagging_omits() {
        let dir = tempfile::tempdir().expect("a directory");
        let store = open(dir.path()).await;
        let (kept, kept_blobs, kept_tags) = sequence(&store, [b"kept", b"kept nar"]).await;
        let (omitted, omitted_blobs, omitted_tags) =
            sequence(&store, [b"omitted", b"omitted nar"]).await;
        let file = store.add_slice(b"a file").temp_tag().await.expect("a blob");
        let files = [file.hash()];
        store
            .tag(&PREFIX, [kept, omitted, HashAndFormat::raw(file.hash())])
            .await
            .expect("all kept");
        drop((kept_tags, omitted_tags, file));
        ProtocolHandler::shutdown(&store).await;

        let store = open(dir.path()).await;
        collected(&store).await;
        assert_eq!(holds(&store, &kept_blobs).await, [true; 3]);
        assert_eq!(holds(&store, &omitted_blobs).await, [true; 3]);
        assert_eq!(holds(&store, &files).await, [true]);

        store.tag(&PREFIX, [kept]).await.expect("one kept");
        collected(&store).await;
        assert_eq!(holds(&store, &kept_blobs).await, [true; 3]);
        assert_eq!(holds(&store, &omitted_blobs).await, [false; 3]);
        assert_eq!(holds(&store, &files).await, [false]);
    }

    // Three consumers tag in one store, each under its prefix, and one prefix's text begins
    // another's. Each tagging of nothing empties its own consumer's record and leaves the other
    // consumers' records and a tag set outside every prefix.
    #[tokio::test(flavor = "multi_thread")]
    async fn consumers_records_survive_each_others_taggings() {
        let prefixes = [
            Prefix::from_static("closure"),
            Prefix::from_static("model"),
            Prefix::from_static("models"),
        ];
        let store = Store::memory(&endpoint(1, &MemoryLookup::new()).await);
        let (closure, _, _held) = sequence(&store, [b"metadata", b"nar"]).await;
        let blob = store.add_slice(b"model").temp_tag().await.expect("a blob");
        let model = HashAndFormat::raw(blob.hash());
        let other = Tag::from("other");
        store
            .tags()
            .set(&other, Hash::new(b"other"))
            .await
            .expect("a tag");
        let kept = [vec![closure], vec![model], vec![model]];
        for (prefix, contents) in prefixes.iter().zip(&kept) {
            store.tag(prefix, contents.clone()).await.expect("tagged");
        }
        let tagged = async || {
            let mut tagged = Vec::new();
            for prefix in &prefixes {
                let contents = store.tagged(prefix).await.expect("the record");
                tagged.push(contents.into_iter().collect::<Vec<_>>());
            }
            tagged
        };
        assert_eq!(tagged().await, kept);

        for (index, prefix) in prefixes.iter().enumerate() {
            store
                .tag(prefix, [] as [Hash; 0])
                .await
                .expect("no content");
            let mut others = kept.to_vec();
            others[index].clear();
            assert_eq!(tagged().await, others, "after {prefix}");
            assert!(store.tags().get(&other).await.expect("the tag").is_some());
            store
                .tag(prefix, kept[index].clone())
                .await
                .expect("tagged again");
        }
    }

    // A tag of the per-content form under a prefix is what its consumer keeps until the
    // consumer next tags, which deletes it and keeps the content by its record alone.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_per_content_tag_gives_way_to_the_record() {
        let store = Store::memory(&endpoint(1, &MemoryLookup::new()).await);
        let (sequence, _, _held) = sequence(&store, [b"metadata", b"nar"]).await;
        let name = Tag::from(format!("{PREFIX}{}", sequence.hash));
        store.tags().set(&name, sequence).await.expect("a tag");
        let tagged = store.tagged(&PREFIX).await.expect("the record");
        assert_eq!(tagged, BTreeSet::from([sequence]));
        store.tag(&PREFIX, [sequence]).await.expect("tagged");
        assert!(store.tags().get(&name).await.expect("the tag").is_none());
        let tagged = store.tagged(&PREFIX).await.expect("the record");
        assert_eq!(tagged, BTreeSet::from([sequence]));
    }

    // The sizes of content arrive before the content. After the request for them the store
    // records the size of a hash sequence and of every blob it lists, and holds of each blob no
    // more than its last chunk group, which is what a fetch measures the disk against. The fetch
    // then holds every blob whole.
    #[tokio::test(flavor = "multi_thread")]
    async fn sizes_arrive_before_content() {
        const LARGE: usize = 300 << 10;
        const SMALL: usize = 70 << 10;
        let lookup = MemoryLookup::new();
        let publisher = endpoint(1, &lookup).await;
        let published = Store::memory(&publisher);
        let (large, small) = (vec![1; LARGE], vec![2; SMALL]);
        let (content, blobs, _held) = sequence(&published, [&large, &small]).await;
        let router = Router::builder(publisher.clone())
            .accept(ALPN, published)
            .spawn();

        let store = Store::memory(&endpoint(2, &lookup).await);
        store
            .download(content, sizes(content), &[publisher.id()])
            .await
            .expect("the sizes");
        let size = store.size(content).await.expect("the size");
        assert_eq!(size, (LARGE + SMALL + 2 * 32) as u64);
        let local = store.local(content).await.expect("the local state");
        assert!(!local.is_complete());
        let groups = 2 * (16 << 10);
        assert!(
            local.local_bytes() <= 2 * 32 + groups,
            "{} bytes held before the content",
            local.local_bytes()
        );

        store
            .fetch(content, [publisher.id()])
            .await
            .expect("the content");
        assert_eq!(holds(&store, &blobs).await, [true; 3]);
        router.shutdown().await.expect("the router stops");
    }

    // A push into the store is refused before a byte of it is written: the pusher's stream is
    // stopped past its first window, and the store lacks the blob.
    #[tokio::test(flavor = "multi_thread")]
    async fn store_refuses_a_push() {
        let lookup = MemoryLookup::new();
        let host = endpoint(1, &lookup).await;
        let store = Store::memory(&host);
        let router = Router::builder(host.clone())
            .accept(ALPN, store.clone())
            .spawn();
        let pusher = endpoint(2, &lookup).await;
        let blob = vec![7; 4 << 20];
        let hash = Hash::new(&blob);
        let source = ReadonlyMemStore::new([blob]);
        let connection = pusher.connect(host.id(), ALPN).await.expect("a connection");
        let pushed = source
            .remote()
            .execute_push(connection, PushRequest::from(GetRequest::blob(hash)))
            .await;
        assert!(pushed.is_err(), "the push was taken: {pushed:?}");
        assert!(!store.has(hash).await.expect("the blob's status"));
        router.shutdown().await.expect("the router stops");
    }

    // A fetch begun while its provider's process restarts is served by the provider's next
    // process: the dial outlasts the first packets the restart loses, and the fetch neither fails
    // nor falls to another provider.
    #[tokio::test(flavor = "multi_thread")]
    async fn fetch_is_served_across_a_providers_restart() {
        let lookup = MemoryLookup::new();
        let provider = endpoint(1, &lookup).await;
        let (id, address) = (provider.id(), provider.bound_sockets()[0]);
        let (router, _held) = provide(provider, b"before").await;
        let store = Store::memory(&endpoint(2, &lookup).await);
        store
            .fetch(Hash::new(b"before"), [id])
            .await
            .expect("the provider serves before its restart");

        router.shutdown().await.expect("the router stops");
        drop(router);
        let fetched = tokio::spawn({
            let store = store.clone();
            async move { store.fetch(Hash::new(b"after"), [id]).await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let provider = endpoint_on(1, &lookup, address).await;
        let (router, _held) = provide(provider, b"after").await;
        fetched
            .await
            .expect("the fetch's task")
            .expect("the provider's next process serves");
        router.shutdown().await.expect("the router stops");
    }

    /// Returns the router serving a store on `endpoint` that holds `blob`, and the temporary tag
    /// that holds it.
    async fn provide(endpoint: Endpoint, blob: &[u8]) -> (Router, TempTag) {
        let store = Store::memory(&endpoint);
        let held = store.add_slice(blob).temp_tag().await.expect("a blob");
        (Router::builder(endpoint).accept(ALPN, store).spawn(), held)
    }

    /// The bytes of each blob the disk tests write.
    const BLOB: usize = 1 << 20;

    /// The free space the disk tests' stores keep.
    const MIN_FREE: u64 = 1 << 20;

    /// The room above [`MIN_FREE`] the disk tests' stores have beyond their files at open.
    const ROOM: u64 = 4 << 20;

    /// Returns `size` bytes of the keyed BLAKE3 output stream of `seed`.
    fn generate(seed: u8, size: usize) -> Vec<u8> {
        let mut bytes = vec![0; size];
        blake3::Hasher::new_keyed(&[seed; 32])
            .finalize_xof()
            .fill(&mut bytes);
        bytes
    }

    /// Opens the store in `dir` on `endpoint`, backed by `bucket` and keeping [`MIN_FREE`]
    /// free, on a disk whose size is the store's files at open, [`MIN_FREE`] and [`ROOM`], and
    /// returns it with the disk's size.
    async fn sized(
        dir: &Path,
        endpoint: &Endpoint,
        bucket: Arc<dyn ObjectStore>,
    ) -> (Store, Arc<AtomicU64>) {
        let size = Arc::new(AtomicU64::new(u64::MAX));
        let disk = Disk::Sized {
            dir: dir.to_owned(),
            size: size.clone(),
        };
        let bucket = Bucket::new(bucket).with_min_free(MIN_FREE);
        let store = Store::open_with(dir, INTERVAL, disk, endpoint, Some(bucket))
            .await
            .expect("a store");
        let used = cache::used(dir).expect("the store's files");
        size.store(used + MIN_FREE + ROOM, Ordering::SeqCst);
        (store, size)
    }

    /// Returns `count` blobs of [`BLOB`] bytes as a hash sequence, with each blob by its hash.
    fn blobs(count: u8) -> (HashAndFormat, Vec<(Hash, Vec<u8>)>) {
        let blobs: Vec<Vec<u8>> = (0..count).map(|seed| generate(seed, BLOB)).collect();
        let sequence: HashSeq = blobs.iter().map(Hash::new).collect();
        let content = HashAndFormat::hash_seq(Hash::new(sequence.into_inner()));
        (
            content,
            blobs
                .into_iter()
                .map(|blob| (Hash::new(&blob), blob))
                .collect(),
        )
    }

    /// Returns the router of a store in memory on `endpoint` that holds `blobs` as `content`,
    /// and the temporary tags that hold them.
    async fn publish(
        endpoint: Endpoint,
        content: HashAndFormat,
        blobs: &[(Hash, Vec<u8>)],
    ) -> (Router, Vec<TempTag>) {
        let store = Store::memory(&endpoint);
        let mut held = Vec::new();
        for (_, blob) in blobs {
            held.push(store.add_slice(blob).temp_tag().await.expect("a blob"));
        }
        let sequence: HashSeq = blobs.iter().map(|(hash, _)| *hash).collect();
        let root = store
            .add_bytes_with_opts((sequence.into_inner(), BlobFormat::HashSeq))
            .temp_tag()
            .await
            .expect("a sequence");
        assert_eq!(root.hash(), content.hash);
        held.push(root);
        (Router::builder(endpoint).accept(ALPN, store).spawn(), held)
    }

    /// Returns what `work` returns, and the most bytes the files under `dir` held while it ran,
    /// sampled.
    async fn peak<T>(dir: &Path, work: impl Future<Output = T>) -> (T, u64) {
        let mut work = pin!(work);
        let mut peak = 0;
        loop {
            if let Ok(used) = cache::used(dir) {
                peak = peak.max(used);
            }
            tokio::select! {
                done = &mut work => return (done, peak),
                () = tokio::time::sleep(Duration::from_millis(2)) => {}
            }
        }
    }

    /// Asserts that `store` holds each of `blobs` byte for byte, each read as a reader does:
    /// held with no provider, from the disk or the bucket.
    async fn reads_back(store: &Store, blobs: &[(Hash, Vec<u8>)]) {
        for (hash, bytes) in blobs {
            let _held = store.hold(*hash, []).await.expect("the blob");
            let read = store.get_bytes(*hash).await.expect("its bytes");
            assert!(read == bytes.as_slice(), "blob {hash} differs");
        }
    }

    // A store with a bucket keeps content three times its disk's room: the fetch writes the
    // blobs in turn, uploading each and evicting those before it, so the store's files never
    // pass the disk, and every blob reads back whole, restored where it was evicted.
    #[tokio::test(flavor = "multi_thread")]
    async fn content_larger_than_the_disk_flows_through() {
        let lookup = MemoryLookup::new();
        let (content, blobs) = blobs(12);
        let (router, _published) = publish(endpoint(2, &lookup).await, content, &blobs).await;
        let dir = tempfile::tempdir().expect("a directory");
        let bucket = Arc::new(InMemory::new());
        let host = endpoint(1, &lookup).await;
        let (store, size) = sized(dir.path(), &host, bucket.clone()).await;
        store.tag(&PREFIX, [content]).await.expect("tagged");
        let fetch = store.fetch(content, [router.endpoint().id()]);
        let (fetched, most) = peak(dir.path(), fetch).await;
        fetched.expect("the content");
        assert!(
            most <= size.load(Ordering::SeqCst),
            "{most} bytes on the disk"
        );
        for (hash, _) in &blobs {
            let key = object_store::path::Path::from(format!("blobs/{}", hash.to_hex()));
            assert!(bucket.head(&key).await.is_ok(), "blob {hash} uploaded");
        }
        router.shutdown().await.expect("the router stops");
        let ((), most) = peak(dir.path(), reads_back(&store, &blobs)).await;
        assert!(
            most <= size.load(Ordering::SeqCst),
            "{most} bytes on the disk"
        );
        ProtocolHandler::shutdown(&store).await;
    }

    // A blob larger than the room above the floor, with nothing to drop, is refused as full
    // rather than waited for.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_blob_that_cannot_fit_is_refused() {
        let lookup = MemoryLookup::new();
        let large = generate(1, 3 * ROOM as usize);
        let hash = Hash::new(&large);
        let provider = endpoint(2, &lookup).await;
        let published = Store::memory(&provider);
        let _held = published
            .add_slice(&large)
            .temp_tag()
            .await
            .expect("a blob");
        let router = Router::builder(provider).accept(ALPN, published).spawn();
        let dir = tempfile::tempdir().expect("a directory");
        let host = endpoint(1, &lookup).await;
        let (store, _) = sized(dir.path(), &host, Arc::new(InMemory::new())).await;
        store.tag(&PREFIX, [hash]).await.expect("tagged");
        let fetched = store.fetch(hash, [router.endpoint().id()]).await;
        assert!(
            matches!(fetched, Err(Error::Full { needed, .. }) if needed > ROOM),
            "{fetched:?}"
        );
        router.shutdown().await.expect("the router stops");
        ProtocolHandler::shutdown(&store).await;
    }

    /// A bucket in memory that refuses every write as a bucket out of reach does.
    #[derive(Debug)]
    struct Refusing(InMemory);

    impl fmt::Display for Refusing {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("Refusing")
        }
    }

    #[async_trait::async_trait]
    impl ObjectStore for Refusing {
        async fn put_opts(
            &self,
            _: &object_store::path::Path,
            _: object_store::PutPayload,
            _: object_store::PutOptions,
        ) -> object_store::Result<object_store::PutResult> {
            Err(unreachable_bucket())
        }

        async fn put_multipart_opts(
            &self,
            _: &object_store::path::Path,
            _: object_store::PutMultipartOptions,
        ) -> object_store::Result<Box<dyn object_store::MultipartUpload>> {
            Err(unreachable_bucket())
        }

        async fn get_opts(
            &self,
            location: &object_store::path::Path,
            options: object_store::GetOptions,
        ) -> object_store::Result<object_store::GetResult> {
            self.0.get_opts(location, options).await
        }

        fn delete_stream(
            &self,
            locations: BoxStream<'static, object_store::Result<object_store::path::Path>>,
        ) -> BoxStream<'static, object_store::Result<object_store::path::Path>> {
            self.0.delete_stream(locations)
        }

        fn list(
            &self,
            prefix: Option<&object_store::path::Path>,
        ) -> BoxStream<'static, object_store::Result<object_store::ObjectMeta>> {
            self.0.list(prefix)
        }

        async fn list_with_delimiter(
            &self,
            prefix: Option<&object_store::path::Path>,
        ) -> object_store::Result<object_store::ListResult> {
            self.0.list_with_delimiter(prefix).await
        }

        async fn copy_opts(
            &self,
            from: &object_store::path::Path,
            to: &object_store::path::Path,
            options: object_store::CopyOptions,
        ) -> object_store::Result<()> {
            self.0.copy_opts(from, to, options).await
        }
    }

    /// Returns the error of a bucket out of reach.
    fn unreachable_bucket() -> object_store::Error {
        object_store::Error::Generic {
            store: "Refusing",
            source: "unreachable".into(),
        }
    }

    /// Returns once `store` lacks `hash`.
    async fn evicted(store: &Store, hash: Hash) {
        let gone = async {
            while store.has(hash).await.expect("the blob's status") {
                tokio::time::sleep(INTERVAL).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(30), gone)
            .await
            .expect("the blob is evicted");
    }

    // Under pressure, a store evicts a blob the bucket holds and keeps one it could not upload.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_blob_not_yet_uploaded_survives_pressure() {
        let (uploaded, pending) = (generate(1, BLOB), generate(2, BLOB));
        let bucket = InMemory::new();
        let key =
            object_store::path::Path::from(format!("blobs/{}", Hash::new(&uploaded).to_hex()));
        bucket
            .put(&key, uploaded.clone().into())
            .await
            .expect("uploaded");
        let dir = tempfile::tempdir().expect("a directory");
        let host = endpoint(1, &MemoryLookup::new()).await;
        let (store, size) = sized(dir.path(), &host, Arc::new(Refusing(bucket))).await;
        let held = [
            store.add_slice(&uploaded).temp_tag().await.expect("a blob"),
            store.add_slice(&pending).temp_tag().await.expect("a blob"),
        ];
        let hashes = [held[0].hash(), held[1].hash()];
        store.tag(&PREFIX, hashes).await.expect("tagged");
        drop(held);
        size.store(
            cache::used(dir.path()).expect("the files"),
            Ordering::SeqCst,
        );
        evicted(&store, hashes[0]).await;
        collected(&store).await;
        assert!(store.has(hashes[1]).await.expect("the blob's status"));
        ProtocolHandler::shutdown(&store).await;
    }

    // Under pressure, a store spares a blob the bucket holds that a reader holds, and evicts it
    // once the reader lets go.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_blob_being_read_is_not_evicted() {
        let bucket = Arc::new(InMemory::new());
        let dir = tempfile::tempdir().expect("a directory");
        let host = endpoint(1, &MemoryLookup::new()).await;
        let (store, size) = sized(dir.path(), &host, bucket.clone()).await;
        let blob = generate(1, BLOB);
        let hash = Hash::new(&blob);
        let added = store.add_slice(&blob).temp_tag().await.expect("a blob");
        store.tag(&PREFIX, [hash]).await.expect("tagged");
        drop(added);
        let key = object_store::path::Path::from(format!("blobs/{}", hash.to_hex()));
        while bucket.head(&key).await.is_err() {
            tokio::time::sleep(INTERVAL).await;
        }
        let read = store.tags().temp_tag(hash).await.expect("held");
        size.store(
            cache::used(dir.path()).expect("the files"),
            Ordering::SeqCst,
        );
        collected(&store).await;
        collected(&store).await;
        assert!(store.has(hash).await.expect("the blob's status"));
        drop(read);
        evicted(&store, hash).await;
        ProtocolHandler::shutdown(&store).await;
    }

    // A store with a bucket that fetched content three times its disk's room, restarted on an
    // empty disk, reads every blob back whole from the bucket.
    #[tokio::test(flavor = "multi_thread")]
    async fn after_a_restart_on_an_empty_disk_everything_reads() {
        let lookup = MemoryLookup::new();
        let (content, blobs) = blobs(12);
        let (router, _published) = publish(endpoint(2, &lookup).await, content, &blobs).await;
        let bucket = Arc::new(InMemory::new());
        let host = endpoint(1, &lookup).await;
        let dir = tempfile::tempdir().expect("a directory");
        let (store, _) = sized(dir.path(), &host, bucket.clone()).await;
        store.tag(&PREFIX, [content]).await.expect("tagged");
        store
            .fetch(content, [router.endpoint().id()])
            .await
            .expect("the content");
        router.shutdown().await.expect("the router stops");
        ProtocolHandler::shutdown(&store).await;
        drop(store);

        let empty = tempfile::tempdir().expect("a directory");
        let (store, size) = sized(empty.path(), &host, bucket).await;
        let ((), most) = peak(empty.path(), reads_back(&store, &blobs)).await;
        assert!(
            most <= size.load(Ordering::SeqCst),
            "{most} bytes on the disk"
        );
        ProtocolHandler::shutdown(&store).await;
    }

    /// Binds an endpoint under the key of `seed` on loopback alone, with relays disabled, finding
    /// others through `lookup`, which finds it.
    async fn endpoint(seed: u8, lookup: &MemoryLookup) -> Endpoint {
        endpoint_on(seed, lookup, "127.0.0.1:0".parse().expect("an address")).await
    }

    /// Binds an endpoint as [`endpoint`] does, on `address`, again while the endpoint that held
    /// it releases it.
    async fn endpoint_on(seed: u8, lookup: &MemoryLookup, address: SocketAddr) -> Endpoint {
        let mut attempts = 0;
        let endpoint = loop {
            let bound = Endpoint::builder(presets::Minimal)
                .secret_key(SecretKey::from_bytes(&[seed; 32]))
                .relay_mode(RelayMode::Disabled)
                .clear_ip_transports()
                .bind_addr(address)
                .expect("a loopback address")
                .address_lookup(lookup.clone())
                .bind()
                .await;
            match bound {
                Ok(endpoint) => break endpoint,
                Err(_) if attempts < 100 => attempts += 1,
                Err(error) => panic!("an endpoint: {error}"),
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        lookup.add_endpoint_info(endpoint.addr());
        endpoint
    }
}
