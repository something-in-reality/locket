//! [`Store`]: an iroh-blobs store, on disk or in memory, with what a host adds to one: a
//! collector, a download from providers that the disk bounds, the tags of one consumer held
//! exactly, and the wait for a peer to hold content. It is served on [`ALPN`](crate::ALPN).

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::time::{Duration, Instant};

use futures_util::StreamExt as _;
use futures_util::future::try_join_all;
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh::{Endpoint, EndpointId};
use iroh_blobs::api::Tag;
use iroh_blobs::api::blobs::Bitfield;
use iroh_blobs::api::downloader::{DownloadProgressItem, Downloader};
use iroh_blobs::api::remote::{LocalInfo, Remote};
use iroh_blobs::hashseq::HashSeq;
use iroh_blobs::protocol::ObserveRequest;
use iroh_blobs::protocol::{ChunkRanges, ChunkRangesExt as _, ChunkRangesSeq, GetRequest};
use iroh_blobs::provider::events::{EventMask, EventSender, ObserveMode};
use iroh_blobs::store::GcConfig;
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::store::fs::options::Options;
use iroh_blobs::store::mem::MemStore;
use iroh_blobs::{ALPN, BlobFormat, BlobsProtocol, Hash, HashAndFormat};
use tracing::debug;

use crate::error::{Error, Result};
use crate::prefix::Prefix;

/// How often an on-disk store collects the blobs nothing holds.
const COLLECT: Duration = Duration::from_hours(1);

/// How long [`Store::await_completion`] waits between dials of a peer whose connection was lost.
const REDIAL: Duration = Duration::from_secs(1);

/// The requests the store serves: iroh-blobs' defaults, which refuse a push, and observe requests,
/// which [`Store::await_completion`] makes of a peer. Every mode sends no event.
const EVENTS: EventMask = EventMask {
    observe: ObserveMode::None,
    ..EventMask::DEFAULT
};

/// A blob store on a host's endpoint, and the iroh-blobs protocol that serves it there.
///
/// [`Store::open`] opens one on disk and [`Store::memory`] makes one in memory. The store
/// dereferences to [`iroh_blobs::api::Store`], as iroh-blobs' own stores do, so blobs are added,
/// read, exported and tagged through iroh-blobs' API: `add_bytes`, `add_stream`, `add_path`,
/// `reader`, `export`, `tags`. To that API the store adds [`Store::fetch`], which downloads
/// content the store lacks from its providers once the disk holds room for it, [`Store::tag`],
/// which holds exactly the content it is given under one consumer's [`Prefix`], and
/// [`Store::await_completion`], which returns once a peer holds content. An on-disk store
/// collects every blob that no tag holds, hourly.
///
/// Content is a blob or a hash sequence, named as iroh-blobs names it: a [`struct@Hash`] is a
/// blob, and a [`HashAndFormat`] of [`BlobFormat::HashSeq`] is the sequence and every blob it
/// lists.
///
/// As a protocol handler the store serves what it holds to every endpoint its endpoint admits and
/// refuses every push, iroh-blobs' default, so blobs enter it by its own additions and
/// [`Store::fetch`] alone. The router's shutdown writes what the store holds in memory to disk and
/// closes it.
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
/// let store = Store::open("/var/lib/models/blobs", &endpoint).await?;
/// let router = Router::builder(endpoint).accept(object::ALPN, store.clone()).spawn();
/// let held = store.add_path("/srv/model.bin").temp_tag().await?;
/// store.tag(&MODELS, [held.hash()]).await?;
/// # Ok(())
/// # }
///
/// # async fn keep(endpoint: Endpoint, model: iroh_blobs::Hash, publisher: EndpointId) -> object::Result<()> {
/// let store = Store::open("/var/lib/models/blobs", &endpoint).await?;
/// store.tag(&MODELS, [model]).await?;
/// store.fetch(model, [publisher]).await?;
/// store.export(model, "/srv/model.bin").await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Store {
    protocol: BlobsProtocol,
    /// The endpoint the store is served on, which dials providers and peers.
    endpoint: Endpoint,
    /// iroh-blobs' downloader over the store and the endpoint, with its pool of connections.
    downloader: Downloader,
    /// The directory of an on-disk store, whose disk bounds what a fetch writes.
    dir: Option<PathBuf>,
}

impl Store {
    /// Opens the store in `dir`, creating it when absent, with its collector, which takes every
    /// blob that no tag and no temporary tag holds. The store dials providers and peers with
    /// `endpoint`, the one it is served on.
    ///
    /// # Errors
    ///
    /// [`Error::Store`] when the store fails to open.
    pub async fn open(dir: impl AsRef<Path>, endpoint: &Endpoint) -> Result<Store> {
        let gc = GcConfig {
            interval: COLLECT,
            add_protected: None,
        };
        Store::open_with(dir.as_ref(), gc, endpoint).await
    }

    /// Opens the store in `dir`, collecting as `gc` configures.
    async fn open_with(dir: &Path, gc: GcConfig, endpoint: &Endpoint) -> Result<Store> {
        let mut options = Options::new(dir);
        options.gc = Some(gc);
        let blobs = FsStore::load_with_opts(dir.join("blobs.db"), options)
            .await
            .map_err(iroh_blobs::api::Error::other)?;
        Ok(Store::new(&blobs, endpoint, Some(dir.to_owned())))
    }

    /// Returns a store that holds its blobs in memory, without a collector: content it adds stays
    /// while the temporary tag that holds it lives, or while a tag names it. The store dials
    /// providers and peers with `endpoint`, the one it is served on.
    ///
    /// # Panics
    ///
    /// Outside a tokio runtime, whose tasks the store runs on.
    #[must_use]
    pub fn memory(endpoint: &Endpoint) -> Store {
        Store::new(&MemStore::new(), endpoint, None)
    }

    /// Returns the store over `blobs`, on `endpoint`.
    fn new(blobs: &iroh_blobs::api::Store, endpoint: &Endpoint, dir: Option<PathBuf>) -> Store {
        // EVENTS sends no event, so the handler's receiver is dropped.
        let (events, _) = EventSender::channel(1, EVENTS);
        Store {
            protocol: BlobsProtocol::new(blobs, Some(events)),
            endpoint: endpoint.clone(),
            downloader: blobs.downloader(endpoint),
            dir,
        }
    }

    /// Tags exactly `contents` under `prefix`, each under the tag `<prefix><hash>`: sets each tag
    /// that is absent or names other content, then removes every other tag under the prefix, so
    /// the collector takes what none of them holds. Tags outside the prefix stay.
    ///
    /// A prefix belongs to one consumer of the store. It is one segment, so no prefix starts
    /// with another, and a tagging lists and removes its own consumer's tags alone. The tags of
    /// an on-disk store persist across a restart. A consumer tags content before it fetches it,
    /// so content it fetches is never untagged.
    ///
    /// # Errors
    ///
    /// [`Error::Store`] when the store fails to list or write a tag.
    pub async fn tag(
        &self,
        prefix: &Prefix,
        contents: impl IntoIterator<Item = impl Into<HashAndFormat>>,
    ) -> Result<()> {
        let wanted: BTreeMap<Tag, HashAndFormat> = contents
            .into_iter()
            .map(Into::into)
            .map(|content| (prefix.tag(content.hash), content))
            .collect();
        let tags = self.tags();
        let mut held = BTreeMap::new();
        let mut listed = tags.list_prefix(prefix.to_string()).await?;
        while let Some(tag) = listed.next().await {
            let tag = tag?;
            held.insert(tag.name.clone(), HashAndFormat::from(tag));
        }
        for (name, content) in &wanted {
            if held.get(name) != Some(content) {
                tags.set(name, *content).await?;
            }
        }
        for name in held.into_keys() {
            if !wanted.contains_key(&name) {
                tags.delete(name).await?;
            }
        }
        Ok(())
    }

    /// Fetches `content` whole when the store lacks any of it, with iroh-blobs' [`Downloader`]:
    /// from each of `providers` in order, each asked only for what the store still lacks. The
    /// endpoint's own id is left out of `providers`.
    ///
    /// A fetch downloads the content's sizes first, the last chunk of each blob and the hash
    /// sequence that lists them, and a disk without room for the bytes the store lacks refuses
    /// the rest before it is written. The content is held while the fetch runs, and after it by
    /// the tags that name it.
    ///
    /// # Errors
    ///
    /// [`Error::Full`] when the disk lacks room, [`Error::NoProvider`] when `providers` holds no
    /// id but the endpoint's, [`Error::Unserved`] when no provider sends any of it,
    /// [`Error::Fetch`] when no provider serves the rest of what one began, and
    /// [`Error::Store`] when the store fails.
    pub async fn fetch(
        &self,
        content: impl Into<HashAndFormat>,
        providers: impl IntoIterator<Item = EndpointId>,
    ) -> Result<()> {
        let content = content.into();
        let _held = self.tags().temp_tag(content).await?;
        if self.local(content).await?.is_complete() {
            return Ok(());
        }
        let own = self.endpoint.id();
        let providers = providers.into_iter().filter(|provider| *provider != own);
        let providers: Vec<EndpointId> = providers.collect();
        if providers.is_empty() {
            return Err(Error::NoProvider { content });
        }
        self.download(content, sizes(content), &providers).await?;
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
        self.download(content, GetRequest::from(content), &providers)
            .await
    }

    /// Downloads what the store lacks of `request`, a request for `content` or a part of it, from
    /// each of `providers` in order, and logs at `debug` each provider that fails, with how long
    /// it was tried.
    async fn download(
        &self,
        content: HashAndFormat,
        request: GetRequest,
        providers: &[EndpointId],
    ) -> Result<()> {
        let fetch =
            |source: Box<dyn std::error::Error + Send + Sync>| Error::Fetch { content, source };
        let download = self.downloader.download(request, providers.to_vec());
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
                    debug!(provider = %id, ?elapsed, content = %content.hash, "a provider failed");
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

    /// Returns the size of `content` in bytes, as the store's blobs record their sizes: of a
    /// blob, and of a hash sequence with every blob it lists.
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

    /// Returns once `peer`, dialled with the store's endpoint, holds `content` whole, as
    /// iroh-blobs' observe request reports each blob: its
    /// [`await_completion`](iroh_blobs::api::blobs::ObserveProgress::await_completion), of a
    /// peer's blobs. A hash sequence's hashes are read from this store.
    ///
    /// The future stays pending while `peer` lacks a blob, and a connection to `peer` that is
    /// lost, as when its process restarts, is dialled again every [`REDIAL`] until `peer`
    /// answers, and the observation starts over on it; the caller bounds it.
    ///
    /// # Errors
    ///
    /// [`Error::Store`] when this store lacks the hash sequence `content` names or holds other
    /// than whole hashes there, [`Error::Connect`] when `peer` is unreachable at the first dial,
    /// and [`Error::Observe`] when an observation fails on a connection that stays open.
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
            let Err(source) = try_join_all(observed).await else {
                return Ok(());
            };
            let Some(lost) = connection.close_reason() else {
                return Err(Error::Observe {
                    content,
                    provider: peer,
                    source,
                });
            };
            debug!(%peer, %lost, "the connection was lost; dialling again");
            connection = self.redial(peer).await;
        }
    }

    /// Returns a connection to `peer`, dialled every [`REDIAL`] until it answers.
    async fn redial(&self, peer: EndpointId) -> Connection {
        loop {
            match self.endpoint.connect(peer, ALPN).await {
                Ok(connection) => return connection,
                Err(error) => debug!(%peer, %error, "failed to dial again"),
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

    /// Returns the bytes free to this process on the store's disk, unbounded for a store in
    /// memory.
    fn available(&self) -> Result<u64> {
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

/// Returns the request for the sizes of `content`: the last chunk of a blob, which carries its
/// verified size, and of a hash sequence the sequence whole and the last chunk of each blob it
/// lists.
fn sizes(content: HashAndFormat) -> GetRequest {
    let ranges = match content.format {
        BlobFormat::Raw => ChunkRangesSeq::from_ranges([ChunkRanges::last_chunk()]),
        BlobFormat::HashSeq => {
            ChunkRangesSeq::from_ranges_infinite([ChunkRanges::all(), ChunkRanges::last_chunk()])
        }
    };
    GetRequest::new(content.hash, ranges)
}

/// Returns once the peer of `connection` holds the whole blob `hash`, as `remote`'s observation of
/// it reports: the first bitfield is the peer's state, and each after is a change to it.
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
        format!("observation of `{hash}` ended before the peer held it"),
    ))
}

impl ProtocolHandler for Store {
    /// Serves the blobs the store holds over `connection`, and refuses every push into it.
    async fn accept(&self, connection: Connection) -> std::result::Result<(), AcceptError> {
        self.protocol.accept(connection).await
    }

    /// Writes what the store holds in memory to disk, and closes it.
    async fn shutdown(&self) {
        self.protocol.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use std::future;
    use std::sync::Arc;

    use iroh::address_lookup::memory::MemoryLookup;
    use iroh::endpoint::presets;
    use iroh::protocol::Router;
    use iroh::{RelayMode, SecretKey};
    use iroh_blobs::api::TempTag;
    use iroh_blobs::protocol::{GetRequest, PushRequest};
    use iroh_blobs::store::ProtectOutcome;
    use iroh_blobs::store::readonly_mem::ReadonlyMemStore;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    use super::*;

    /// How often a test's store collects.
    const INTERVAL: Duration = Duration::from_millis(50);

    /// Opens the store in `dir`, collecting every [`INTERVAL`] and reporting each collection's
    /// start on the receiver it returns, through the collector's protection callback.
    async fn open(dir: &Path) -> (Store, UnboundedReceiver<()>) {
        let endpoint = endpoint(1, &MemoryLookup::new()).await;
        let (runs, started) = unbounded_channel::<()>();
        let gc = GcConfig {
            interval: INTERVAL,
            add_protected: Some(Arc::new(move |_| {
                runs.send(()).ok();
                Box::pin(future::ready(ProtectOutcome::Continue))
            })),
        };
        let store = Store::open_with(dir, gc, &endpoint).await.expect("a store");
        (store, started)
    }

    /// Returns once a collection that started after this call has finished: the second start
    /// reported on `started` follows the first collection's end.
    async fn collected(started: &mut UnboundedReceiver<()>) {
        while started.try_recv().is_ok() {}
        let two = async {
            for _ in 0..2 {
                started
                    .recv()
                    .await
                    .expect("the collector reports each start");
            }
        };
        tokio::time::timeout(Duration::from_secs(30), two)
            .await
            .expect("the collector runs");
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

    // Tags persist across a restart, and once a tagging omits a hash sequence or a blob, the
    // collector takes it whole and spares what stays tagged.
    #[tokio::test(flavor = "multi_thread")]
    async fn collector_takes_what_tagging_omits() {
        let dir = tempfile::tempdir().expect("a directory");
        let (store, _started) = open(dir.path()).await;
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

        let (store, mut started) = open(dir.path()).await;
        collected(&mut started).await;
        assert_eq!(holds(&store, &kept_blobs).await, [true; 3]);
        assert_eq!(holds(&store, &omitted_blobs).await, [true; 3]);
        assert_eq!(holds(&store, &files).await, [true]);

        store.tag(&PREFIX, [kept]).await.expect("one kept");
        collected(&mut started).await;
        assert_eq!(holds(&store, &kept_blobs).await, [true; 3]);
        assert_eq!(holds(&store, &omitted_blobs).await, [false; 3]);
        assert_eq!(holds(&store, &files).await, [false]);
    }

    /// Returns the name of every tag `store` holds.
    async fn names(store: &Store) -> Vec<Tag> {
        let mut names = Vec::new();
        let mut listed = store.tags().list().await.expect("the tags");
        while let Some(tag) = listed.next().await {
            names.push(tag.expect("a tag").name);
        }
        names
    }

    // Three consumers tag in one store, each under its prefix, and one prefix's text begins
    // another's. Each tagging of nothing removes its own consumer's tag and leaves the other
    // consumers' tags and a tag set outside every prefix.
    #[tokio::test(flavor = "multi_thread")]
    async fn consumers_tags_survive_each_others_taggings() {
        let (closures, model, models) = (
            Prefix::from_static("closure"),
            Prefix::from_static("model"),
            Prefix::from_static("models"),
        );
        let store = Store::memory(&endpoint(1, &MemoryLookup::new()).await);
        let (closure, _, _held) = sequence(&store, [b"metadata", b"nar"]).await;
        let blob = store.add_slice(b"model").temp_tag().await.expect("a blob");
        let other = Tag::from("other");
        store
            .tags()
            .set(&other, Hash::new(b"other"))
            .await
            .expect("a tag");
        let tag_all = async || {
            store.tag(&closures, [closure]).await.expect("a closure");
            store.tag(&model, [blob.hash()]).await.expect("a model");
            store.tag(&models, [blob.hash()]).await.expect("a model");
        };
        tag_all().await;
        let all = [
            closures.tag(closure.hash),
            model.tag(blob.hash()),
            models.tag(blob.hash()),
            other,
        ];
        assert_eq!(names(&store).await, all);
        let kept = store.tags().get(&all[1]).await.expect("the tag");
        assert_eq!(
            kept.map(HashAndFormat::from),
            Some(HashAndFormat::raw(blob.hash()))
        );

        for (index, prefix) in [&closures, &model, &models].into_iter().enumerate() {
            store
                .tag(prefix, [] as [Hash; 0])
                .await
                .expect("no content");
            let mut others = all.to_vec();
            others.remove(index);
            assert_eq!(names(&store).await, others, "after {prefix}");
            tag_all().await;
        }
    }

    // A tag under the prefix that names other content than its hash's is set again.
    #[tokio::test(flavor = "multi_thread")]
    async fn tagging_sets_a_tag_that_names_other_content() {
        let store = Store::memory(&endpoint(1, &MemoryLookup::new()).await);
        let (sequence, _, _held) = sequence(&store, [b"metadata", b"nar"]).await;
        let name = PREFIX.tag(sequence.hash);
        store
            .tags()
            .set(&name, HashAndFormat::raw(sequence.hash))
            .await
            .expect("a tag");
        store.tag(&PREFIX, [sequence]).await.expect("tagged");
        let held = store.tags().get(&name).await.expect("the tag");
        assert_eq!(held.map(HashAndFormat::from), Some(sequence));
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
}
