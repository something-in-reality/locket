//! [`Store`], an iroh-blobs store with what a host adds to one.

use std::collections::BTreeSet;
use std::io;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::pin::pin;
#[cfg(test)]
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt as _;
use futures_util::future::try_join_all;
use iroh::EndpointId;
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh_blobs::api::TempTag;
use iroh_blobs::api::blobs::{AddProgress, Bitfield};
use iroh_blobs::api::downloader::{DownloadProgressItem, Downloader};
use iroh_blobs::api::remote::{LocalInfo, Remote};
use iroh_blobs::hashseq::HashSeq;
use iroh_blobs::protocol::ObserveRequest;
use iroh_blobs::protocol::{ChunkRanges, ChunkRangesExt as _, ChunkRangesSeq, GetRequest};
use iroh_blobs::store::GcConfig;
#[cfg(test)]
use iroh_blobs::store::ProtectOutcome;
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::store::fs::options::Options;
use iroh_blobs::store::mem::MemStore;
use iroh_blobs::{BlobFormat, BlobsProtocol, Hash, HashAndFormat};
use net::Endpoint;
#[cfg(test)]
use tokio::sync::watch;
use tracing::debug;

use crate::ALPN;
use crate::error::{Error, Result};
use crate::kept::Kept;
use crate::serving::Serving;

/// How often an on-disk store collects what it no longer keeps.
const COLLECT: Duration = Duration::from_hours(1);

/// How long a store holds a blob added and not yet named ([`Store::keep_unnamed`]).
pub const UNNAMED: Duration = Duration::from_hours(1);

/// How long [`Store::await_completion`] waits between dials of a peer whose connection was lost.
const REDIAL: Duration = Duration::from_secs(1);

/// A blob store on a host's endpoint, and the iroh-blobs protocol that serves it there.
///
/// [`Store::open`] opens one on disk, [`Store::memory`] in memory. The store dereferences to
/// [`iroh_blobs::api::Store`], so blobs are added, read, exported and held through iroh-blobs'
/// API. The store adds:
///
/// - [`Store::fetch`], which brings content from providers into the store, and [`Store::hold`],
///   which holds it on the disk for a reader;
/// - [`Store::keep`], which keeps exactly what the log names, and [`Store::keep_unnamed`], which
///   holds a blob added and not yet named for [`UNNAMED`];
/// - [`Store::await_completion`], which returns once a peer holds content.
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
/// One store publishes a file, which an entry names; a store host keeps what the entry names,
/// fetches it from the entry's author, and exports it:
///
/// ```no_run
/// use blob::{Content, Kept, Store};
/// use identity::Format;
/// use net::Endpoint;
///
/// # async fn publish(endpoint: Endpoint, models: log::Table) -> Result<(), Box<dyn std::error::Error>> {
/// let store = Store::open("/var/lib/models/blobs", &endpoint).await?;
/// let router = endpoint.router().accept(blob::ALPN, store.clone()).spawn();
/// let added = store.add_path("/srv/model.bin").temp_tag().await?;
/// models.set("large", Content::from(added.hash()).encode().into()).await?;
/// store.keep_unnamed(added);
/// # Ok(())
/// # }
///
/// # async fn keep(endpoint: Endpoint, kept: Kept, model: Content) -> blob::Result<()> {
/// let store = Store::open("/var/lib/locket/blobs", &endpoint).await?;
/// store.keep(&kept).await?;
/// for (content, provider) in kept.contents() {
///     store.fetch(content, [provider]).await?;
/// }
/// let _held = store.hold(model, []).await?;
/// store.export(model.hash, "/srv/model.bin").await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Store {
    protocol: BlobsProtocol,
    /// The requests `protocol` serves.
    serving: Serving,
    /// The endpoint the store is served on and dials from.
    pub(crate) endpoint: Endpoint,
    /// iroh-blobs' downloader over the store and the endpoint.
    downloader: Downloader,
    /// The directory of an on-disk store, whose disk bounds what a fetch writes.
    dir: Option<PathBuf>,
    /// How long [`Store::keep_unnamed`] holds a blob.
    unnamed: Duration,
    /// The bytes a test's disk has free, in place of the disk's own.
    #[cfg(test)]
    room: Option<u64>,
    /// Each pass of the collector of an on-disk store, counted.
    #[cfg(test)]
    passes: Arc<watch::Sender<u64>>,
}

impl Store {
    /// Opens or creates the store in `dir`, served on and dialling from `endpoint`.
    ///
    /// iroh-blobs' collector deletes every blob that no tag or temporary tag holds, hourly.
    ///
    /// # Errors
    ///
    /// [`Error::Store`] if the store cannot be opened.
    pub async fn open(dir: impl AsRef<Path>, endpoint: &Endpoint) -> Result<Store> {
        Store::open_with(dir.as_ref(), COLLECT, endpoint).await
    }

    /// Opens the store in `dir`, collecting every `interval`.
    async fn open_with(dir: &Path, interval: Duration, endpoint: &Endpoint) -> Result<Store> {
        #[cfg(test)]
        let passes = Arc::new(watch::Sender::new(0));
        let mut options = Options::new(dir);
        options.gc = Some(GcConfig {
            interval,
            #[cfg(not(test))]
            add_protected: None,
            #[cfg(test)]
            add_protected: Some({
                let passes = Arc::downgrade(&passes);
                Arc::new(move |_| {
                    if let Some(passes) = passes.upgrade() {
                        passes.send_modify(|passes| *passes += 1);
                    }
                    Box::pin(async { ProtectOutcome::Continue })
                })
            }),
        });
        let blobs = FsStore::load_with_opts(dir.join("blobs.db"), options)
            .await
            .map_err(iroh_blobs::api::Error::other)?;
        let store = Store::new(&blobs, endpoint, Some(dir.to_owned()));
        #[cfg(test)]
        let store = Store { passes, ..store };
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
        Store::new(&MemStore::new(), endpoint, None)
    }

    /// Returns the store over `blobs`, in `dir` on disk, on `endpoint`.
    fn new(blobs: &iroh_blobs::api::Store, endpoint: &Endpoint, dir: Option<PathBuf>) -> Store {
        let (protocol, serving) = Serving::protocol(blobs);
        Store {
            protocol,
            serving,
            endpoint: endpoint.clone(),
            downloader: blobs.downloader(endpoint.get_ref()),
            dir,
            unnamed: UNNAMED,
            #[cfg(test)]
            room: None,
            #[cfg(test)]
            passes: Arc::default(),
        }
    }

    /// Adds the hash sequence that lists `hashes`, as [`add_bytes`] adds a blob.
    ///
    /// [`add_bytes`]: iroh_blobs::api::blobs::Blobs::add_bytes
    pub fn add_hash_seq(&self, hashes: impl IntoIterator<Item = Hash>) -> AddProgress<'_> {
        let sequence: HashSeq = hashes.into_iter().collect();
        self.add_bytes_with_opts((sequence.into_inner(), BlobFormat::HashSeq))
    }

    /// Keeps exactly what `kept` names: one tag per name, holding its content, and no other tag.
    ///
    /// A tag of a hash sequence holds every blob it lists. Once a name's tag is gone, iroh-blobs'
    /// collector deletes its content unless another tag or a temporary tag holds it. Content the
    /// store lacks is tagged all the same; a caller fetches it from its provider
    /// ([`Kept::contents`]), and the tag holds each blob as it arrives. An on-disk store's tags
    /// persist across a restart.
    ///
    /// A store host calls it with what its copy of the log names, as that changes: the entries of
    /// every topic with the segment [`SEGMENT`](crate::SEGMENT), folded from the log server's
    /// records by [`Kept::insert_record`], with what the core's records name.
    ///
    /// # Errors
    ///
    /// [`Error::Store`] if the store fails.
    pub async fn keep(&self, kept: &Kept) -> Result<()> {
        let wanted = kept.tags();
        let mut held = Vec::new();
        let mut tags = self.tags().list().await?;
        while let Some(tag) = tags.next().await {
            let tag = tag?;
            held.push((tag.name.clone(), HashAndFormat::from(tag)));
        }
        for (name, content) in &held {
            if wanted.get(name) != Some(content) {
                self.tags().delete(name).await?;
            }
        }
        for (name, content) in wanted {
            if !held.contains(&(name.clone(), content)) {
                self.tags().set(name, content).await?;
            }
        }
        Ok(())
    }

    /// Holds `added`, a blob added and not yet named, for [`UNNAMED`], or until the store
    /// closes, then drops it: what the log names by then the store hosts have fetched or keep
    /// by their tags, and the collector deletes the rest.
    pub fn keep_unnamed(&self, added: TempTag) {
        self.serving.hold(added, self.unnamed);
    }

    /// Brings `content` into the store: for a caller that only stores the bytes, which a tag
    /// keeps ([`Store::keep`]); a caller that reads them calls [`Store::hold`].
    ///
    /// What the store lacks comes from `providers` in order, with iroh-blobs' [`Downloader`];
    /// the endpoint's own id is skipped.
    ///
    /// The store fetches the content's verified sizes first; if the disk lacks room for the rest,
    /// the fetch stops before writing it. The content is held while the fetch runs, and
    /// afterwards only by a tag or a temporary tag.
    ///
    /// # Errors
    ///
    /// - [`Error::Full`] if the disk lacks room.
    /// - [`Error::NoProvider`] if `providers` names none but this endpoint and the store lacks
    ///   content.
    /// - [`Error::Unserved`] if no provider serves any of it.
    /// - [`Error::Fetch`] if no provider serves the rest of a fetch begun.
    /// - [`Error::Store`] if the store fails.
    pub async fn fetch(
        &self,
        content: impl Into<HashAndFormat>,
        providers: impl IntoIterator<Item = EndpointId>,
    ) -> Result<()> {
        let _held = self.hold(content, providers).await?;
        Ok(())
    }

    /// Holds `content` whole on the store's disk until the returned temporary tag drops: for a
    /// caller that reads the bytes; a caller that only keeps them calls [`Store::fetch`]. What the
    /// store lacks is fetched from `providers` as [`Store::fetch`] fetches it.
    ///
    /// # Errors
    ///
    /// As [`Store::fetch`].
    pub async fn hold(
        &self,
        content: impl Into<HashAndFormat>,
        providers: impl IntoIterator<Item = EndpointId>,
    ) -> Result<TempTag> {
        let content = content.into();
        let providers = self.providers(providers);
        let held = self.tags().temp_tag(content).await?;
        self.fetch_here(content, &providers).await?;
        Ok(held)
    }

    /// Returns `providers` but the endpoint's own id.
    fn providers(&self, providers: impl IntoIterator<Item = EndpointId>) -> Vec<EndpointId> {
        let own = self.endpoint.id();
        let providers = providers.into_iter().filter(|provider| *provider != own);
        providers.collect()
    }

    /// Fetches what the store lacks of `content`, held by the caller, from `providers`, as
    /// [`Store::fetch`] states.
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
        let mut size = 0;
        for blob in self.listed(content).await? {
            size += self.blobs().observe(blob).await?.size();
        }
        Ok(size)
    }

    /// Returns once `peer` holds `content` whole, as iroh-blobs' observe request reports it.
    /// `peer` may be this endpoint's own id, which this store answers from itself.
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
        let blobs = self.listed(content.into()).await?;
        if peer == self.endpoint.id() {
            return self.completed(blobs).await;
        }
        let mut connection =
            self.endpoint
                .connect(peer, &ALPN)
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

    /// Returns the blobs of `content`: its hash, and each blob its hash sequence lists.
    ///
    /// # Errors
    ///
    /// [`Error::Store`] if the store fails, or does not hold the hash sequence whole.
    async fn listed(&self, content: HashAndFormat) -> Result<BTreeSet<Hash>> {
        let mut listed = BTreeSet::from([content.hash]);
        if content.format.is_hash_seq() {
            let sequence = HashSeq::try_from(self.get_bytes(content.hash).await?);
            listed.extend(sequence.map_err(iroh_blobs::api::Error::other)?);
        }
        Ok(listed)
    }

    /// Returns once this store holds each of `blobs` whole.
    async fn completed(&self, blobs: BTreeSet<Hash>) -> Result<()> {
        for blob in blobs {
            self.blobs().observe(blob).await_completion().await?;
        }
        Ok(())
    }

    /// Returns a connection to `peer`, dialled every [`REDIAL`] until it answers.
    async fn redial(&self, peer: EndpointId) -> Connection {
        loop {
            match self.endpoint.connect(peer, &ALPN).await {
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
        #[cfg(test)]
        if let Some(room) = self.room {
            return Ok(room);
        }
        let Some(dir) = &self.dir else {
            return Ok(u64::MAX);
        };
        let disk = rustix::fs::statvfs(dir).map_err(|source| Error::Disk {
            path: dir.clone(),
            source: source.into(),
        })?;
        Ok(disk.f_bavail.saturating_mul(disk.f_frsize))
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

    /// Ends the requests being served and drops the blobs held unnamed, then flushes the store to
    /// disk and closes it.
    async fn shutdown(&self) {
        self.serving.close().await;
        self.protocol.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use identity::Format as _;
    use iroh::SecretKey;
    use iroh::protocol::Router;
    use iroh_blobs::api::TempTag;
    use iroh_blobs::protocol::{GetRequest, PushRequest};
    use iroh_blobs::store::readonly_mem::ReadonlyMemStore;
    use log::{Entry, Offset, Record, Topic};
    use net::Loopback;

    use super::*;
    use crate::kept::Content;

    /// How often a test's store collects.
    const INTERVAL: Duration = Duration::from_millis(50);

    /// Opens the store in `dir`, collecting every [`INTERVAL`].
    async fn open(dir: &Path) -> Store {
        let endpoint = endpoint(1, &Loopback::default()).await;
        Store::open_with(dir, INTERVAL, &endpoint)
            .await
            .expect("a store")
    }

    /// Returns once a pass of `store`'s collector that started after this call has finished: the
    /// second pass to begin after it.
    async fn collected(store: &Store) {
        let mut passes = store.passes.subscribe();
        let first = *passes.borrow_and_update();
        let two = passes.wait_for(|passes| *passes >= first + 2);
        tokio::time::timeout(Duration::from_secs(30), two)
            .await
            .expect("the collector runs")
            .expect("the store is open");
    }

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
        let tag = store
            .add_hash_seq(held.iter().map(TempTag::hash))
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

    /// The topic of the tests' entries, a container of an app.
    fn photos() -> Topic {
        "site/blobs/photos".parse().expect("a topic")
    }

    /// Returns the record at `offset` of `author`'s entry of `key`, naming `content`, or removing
    /// the key where `None`.
    fn entry(
        offset: u64,
        author: EndpointId,
        key: &str,
        content: Option<HashAndFormat>,
    ) -> Record<Vec<u8>> {
        let value = content.map(|content| Content::from(content).encode().into());
        let entry = Entry {
            key: key.to_owned(),
            value,
        };
        Record {
            offset: Offset::from(offset),
            time: Default::default(),
            author,
            payload: entry.encode(),
        }
    }

    // A store dropped without a shutdown closes: its directory opens again once its runtime has
    // closed its database, as when the process holding it crashes.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_dropped_store_closes() {
        let dir = tempfile::tempdir().expect("a directory");
        drop(open(dir.path()).await);
        let endpoint = endpoint(2, &Loopback::default()).await;
        let reopened = async {
            loop {
                match Store::open_with(dir.path(), INTERVAL, &endpoint).await {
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

    // What the log's entries name survives the collector, across a restart: a blob, and a hash
    // sequence with every blob it lists. An entry that removes its key, or names other content,
    // releases what it named, which the collector deletes; an entry of a topic without the
    // segment `blobs` names nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_collector_deletes_what_no_entry_names() {
        let dir = tempfile::tempdir().expect("a directory");
        let store = open(dir.path()).await;
        let author = store.endpoint.id();
        let (album, album_blobs, album_held) = sequence(&store, [b"one", b"two"]).await;
        let photo = store
            .add_slice(b"a photo")
            .temp_tag()
            .await
            .expect("a blob");
        let note = store.add_slice(b"a note").temp_tag().await.expect("a blob");
        let (photos, notes) = (photos(), "site/notes".parse().expect("a topic"));
        let mut kept = Kept::default();
        kept.insert_record(&photos, &entry(0, author, "album", Some(album)));
        kept.insert_record(
            &photos,
            &entry(1, author, "photo", Some(photo.hash().into())),
        );
        kept.insert_record(&notes, &entry(2, author, "note", Some(note.hash().into())));
        assert_eq!(kept.len(), 2);
        store.keep(&kept).await.expect("kept");
        let (photo, note) = ([photo.hash()], [note.hash()]);
        drop((album_held, note, photo));
        ProtocolHandler::shutdown(&store).await;
        drop(store);

        let store = open(dir.path()).await;
        collected(&store).await;
        assert_eq!(holds(&store, &album_blobs).await, [true; 3]);
        assert_eq!(holds(&store, &photo).await, [true]);
        assert_eq!(holds(&store, &note).await, [false]);

        kept.insert_record(&photos, &entry(3, author, "album", None));
        kept.insert_record(&photos, &entry(4, author, "photo", Some(album)));
        assert_eq!(kept.get(&photos, "photo"), Some(Content::from(album)));
        store.keep(&kept).await.expect("kept");
        collected(&store).await;
        assert_eq!(holds(&store, &album_blobs).await, [true; 3]);
        assert_eq!(holds(&store, &photo).await, [false]);

        kept.insert_record(&photos, &entry(5, author, "photo", None));
        store.keep(&kept).await.expect("kept");
        collected(&store).await;
        assert_eq!(holds(&store, &album_blobs).await, [false; 3]);
        ProtocolHandler::shutdown(&store).await;
    }

    // A blob added and not yet named is held for the store's bound, then deleted by the
    // collector.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_unnamed_blob_is_kept_for_the_bound() {
        const BOUND: Duration = Duration::from_secs(2);
        let dir = tempfile::tempdir().expect("a directory");
        let store = Store {
            unnamed: BOUND,
            ..open(dir.path()).await
        };
        let added = store
            .add_slice(b"unnamed")
            .temp_tag()
            .await
            .expect("a blob");
        let blob = [added.hash()];
        let since = Instant::now();
        store.keep_unnamed(added);
        collected(&store).await;
        assert!(since.elapsed() < BOUND, "the collector outran the bound");
        assert_eq!(holds(&store, &blob).await, [true]);
        tokio::time::sleep(BOUND).await;
        collected(&store).await;
        assert_eq!(holds(&store, &blob).await, [false]);
        ProtocolHandler::shutdown(&store).await;
    }

    // The sizes of content arrive before the content. After the request for them the store
    // records the size of a hash sequence and of every blob it lists, and holds of each blob no
    // more than its last chunk group, which is what a fetch measures the disk against. The fetch
    // then holds every blob whole.
    #[tokio::test(flavor = "multi_thread")]
    async fn sizes_arrive_before_content() {
        const LARGE: usize = 300 << 10;
        const SMALL: usize = 70 << 10;
        let lookup = Loopback::default();
        let publisher = endpoint(1, &lookup).await;
        let published = Store::memory(&publisher);
        let (large, small) = (vec![1; LARGE], vec![2; SMALL]);
        let (content, blobs, _held) = sequence(&published, [&large, &small]).await;
        let router = publisher.router().accept(ALPN, published).spawn();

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
        let lookup = Loopback::default();
        let host = endpoint(1, &lookup).await;
        let store = Store::memory(&host);
        let router = host.router().accept(ALPN, store.clone()).spawn();
        let pusher = endpoint(2, &lookup).await;
        let blob = vec![7; 4 << 20];
        let hash = Hash::new(&blob);
        let source = ReadonlyMemStore::new([blob]);
        let connection = pusher
            .connect(host.id(), &ALPN)
            .await
            .expect("a connection");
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
        let lookup = Loopback::stable();
        let provider = endpoint(1, &lookup).await;
        let id = provider.id();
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
        let provider = endpoint(1, &lookup).await;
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
        (endpoint.router().accept(ALPN, store).spawn(), held)
    }

    /// The bytes free on the disk of [`a_blob_that_cannot_fit_is_refused`]'s store.
    const ROOM: usize = 4 << 20;

    // A blob larger than the disk's free space is refused as full once its size arrives, rather
    // than waited for.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_blob_that_cannot_fit_is_refused() {
        let network = Loopback::default();
        let mut large = vec![0; 3 * ROOM];
        blake3::Hasher::new_keyed(&[1; 32])
            .finalize_xof()
            .fill(&mut large);
        let provider = endpoint(2, &network).await;
        let (router, _held) = provide(provider, &large).await;
        let dir = tempfile::tempdir().expect("a directory");
        let host = endpoint(1, &network).await;
        let mut store = Store::open_with(dir.path(), INTERVAL, &host)
            .await
            .expect("a store");
        store.room = Some(ROOM as u64);
        let content = HashAndFormat::raw(Hash::new(&large));
        let fetched = store.fetch(content, [router.endpoint().id()]).await;
        assert!(
            matches!(fetched, Err(Error::Full { needed, available: ROOM_U64, .. }) if needed > ROOM_U64),
            "{fetched:?}"
        );
        router.shutdown().await.expect("the router stops");
        ProtocolHandler::shutdown(&store).await;
    }

    /// [`ROOM`] as the disk counts it.
    const ROOM_U64: u64 = ROOM as u64;

    /// Binds an endpoint under the key of `seed` on `network`.
    async fn endpoint(seed: u8, network: &Loopback) -> Endpoint {
        let builder = net::Builder::new(SecretKey::from_bytes(&[seed; 32]), None);
        builder
            .loopback(network)
            .admit(net::Open)
            .bind()
            .await
            .expect("an endpoint")
    }
}
