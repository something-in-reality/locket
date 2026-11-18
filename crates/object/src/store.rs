//! [`Store`]: an iroh-blobs store, on disk or in memory, with what a host adds to one: a
//! collector, a fetch from providers that the disk bounds, the tags of one consumer held exactly,
//! and the wait for a peer to hold content. It is served on [`ALPN`](crate::ALPN).

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::time::Duration;

use futures_util::StreamExt as _;
use futures_util::future::try_join_all;
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh::{Endpoint, EndpointId};
use iroh_blobs::api::Tag;
use iroh_blobs::api::blobs::Bitfield;
use iroh_blobs::api::remote::{LocalInfo, Remote};
use iroh_blobs::get::request::{get_hash_seq_and_sizes, get_verified_size};
use iroh_blobs::hashseq::HashSeq;
use iroh_blobs::protocol::ObserveRequest;
use iroh_blobs::provider::events::{EventMask, EventSender, ObserveMode};
use iroh_blobs::store::GcConfig;
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::store::fs::options::Options;
use iroh_blobs::store::mem::MemStore;
use iroh_blobs::{ALPN, BlobFormat, BlobsProtocol, Hash, HashAndFormat};

use crate::error::{Error, Result};
use crate::prefix::Prefix;

/// How often an on-disk store collects the blobs nothing holds.
const COLLECT: Duration = Duration::from_hours(1);

/// The requests the store serves: iroh-blobs' defaults, which refuse a push, and observe requests,
/// which [`Store::observe`] makes of a peer. Every mode sends no event.
const EVENTS: EventMask = EventMask {
    observe: ObserveMode::None,
    ..EventMask::DEFAULT
};

/// The longest hash sequence the store reads the sizes of: 32 bytes for each of a million blobs.
const SEQUENCE: u64 = 32 << 20;

/// A blob store, and the iroh-blobs protocol that serves it.
///
/// [`Store::open`] opens one on disk and [`Store::memory`] makes one in memory. The store
/// dereferences to [`iroh_blobs::api::Store`], as iroh-blobs' own stores do, so blobs are added,
/// read, exported and tagged through iroh-blobs' API: `add_bytes`, `add_stream`, `add_path`,
/// `reader`, `export`, `tags`. To that API the store adds [`Store::fetch`], which fetches content
/// the store lacks from its providers, [`Store::tag`], which holds exactly the content it is given
/// under one consumer's prefix, and [`Store::observe`], which returns once a peer holds content.
/// An on-disk store collects every blob that no tag holds, hourly.
///
/// Content is a blob or a hash sequence, named as iroh-blobs names it: a [`Hash`] is a blob, and a
/// [`HashAndFormat`] of [`BlobFormat::HashSeq`] is the sequence and every blob it lists.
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
/// let store = Store::open("/var/lib/models/blobs").await?;
/// let router = Router::builder(endpoint).accept(object::ALPN, store.clone()).spawn();
/// let held = store.add_path("/srv/model.bin").temp_tag().await?;
/// store.tag(&MODELS, [held.hash()]).await?;
/// # Ok(())
/// # }
///
/// # async fn keep(endpoint: Endpoint, model: iroh_blobs::Hash, publisher: EndpointId) -> object::Result<()> {
/// let store = Store::open("/var/lib/models/blobs").await?;
/// store.tag(&MODELS, [model]).await?;
/// store.fetch(model, &endpoint, [publisher]).await?;
/// store.export(model, "/srv/model.bin").await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Store {
    protocol: BlobsProtocol,
    /// The directory of an on-disk store, whose disk bounds what a fetch writes.
    dir: Option<PathBuf>,
}

impl Store {
    /// Opens the store in `dir`, creating it when absent, with its collector, which takes every
    /// blob that no tag and no temporary tag holds.
    ///
    /// # Errors
    ///
    /// [`Error::Store`] when the store fails to open.
    pub async fn open(dir: impl AsRef<Path>) -> Result<Store> {
        let gc = GcConfig {
            interval: COLLECT,
            add_protected: None,
        };
        Store::open_with(dir.as_ref(), gc).await
    }

    /// Opens the store in `dir`, collecting as `gc` configures.
    async fn open_with(dir: &Path, gc: GcConfig) -> Result<Store> {
        let mut options = Options::new(dir);
        options.gc = Some(gc);
        let blobs = FsStore::load_with_opts(dir.join("blobs.db"), options)
            .await
            .map_err(iroh_blobs::api::Error::other)?;
        Ok(Store::new(&blobs, Some(dir.to_owned())))
    }

    /// Returns a store that holds its blobs in memory, without a collector: content it adds stays
    /// while the temporary tag that holds it lives, or while a tag names it.
    ///
    /// # Panics
    ///
    /// Outside a tokio runtime, whose tasks the store runs on.
    #[must_use]
    pub fn memory() -> Store {
        Store::new(&MemStore::new(), None)
    }

    /// Returns the store over `blobs`.
    fn new(blobs: &iroh_blobs::api::Store, dir: Option<PathBuf>) -> Store {
        // EVENTS sends no event, so the handler's receiver is dropped.
        let (events, _) = EventSender::channel(1, EVENTS);
        Store {
            protocol: BlobsProtocol::new(blobs, Some(events)),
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

    /// Fetches `content` whole when the store lacks any of it, from the first of `providers` that
    /// serves it, each dialled with `endpoint`. `endpoint`'s own id is left out of `providers`.
    ///
    /// A fetch reads the content's size first, and a disk without room for the bytes it lacks
    /// refuses it before anything is written. The content is held while the fetch runs, and
    /// after it by the tags that name it.
    ///
    /// # Errors
    ///
    /// [`Error::Full`] when the disk lacks room, [`Error::NoProvider`] when `providers` holds no
    /// id but `endpoint`'s, [`Error::Connect`] and [`Error::Fetch`] when no provider serves the
    /// content, the last provider's refusal, and [`Error::Store`] when the store fails.
    pub async fn fetch(
        &self,
        content: impl Into<HashAndFormat>,
        endpoint: &Endpoint,
        providers: impl IntoIterator<Item = EndpointId>,
    ) -> Result<()> {
        let content = content.into();
        let _held = self.tags().temp_tag(content).await?;
        if self.local(content).await?.is_complete() {
            return Ok(());
        }
        let own = endpoint.id();
        let mut refusal = None;
        for provider in providers.into_iter().filter(|provider| *provider != own) {
            match self.fetch_from(content, endpoint, provider).await {
                Ok(()) => return Ok(()),
                Err(error @ Error::Full { .. }) => return Err(error),
                Err(error) => refusal = Some(error),
            }
        }
        Err(refusal.unwrap_or(Error::NoProvider { content }))
    }

    /// Fetches `content` from `provider`, once the disk holds room for the bytes the store lacks.
    async fn fetch_from(
        &self,
        content: HashAndFormat,
        endpoint: &Endpoint,
        provider: EndpointId,
    ) -> Result<()> {
        let connection = endpoint
            .connect(provider, ALPN)
            .await
            .map_err(|source| Error::Connect { provider, source })?;
        let fetch = |source| Error::Fetch {
            content,
            provider,
            source: Box::new(source),
        };
        let total = match content.format {
            BlobFormat::Raw => {
                let (size, _) = get_verified_size(&connection, &content.hash)
                    .await
                    .map_err(fetch)?;
                size
            }
            BlobFormat::HashSeq => {
                let (sequence, sizes) =
                    get_hash_seq_and_sizes(&connection, &content.hash, SEQUENCE, None)
                        .await
                        .map_err(fetch)?;
                sizes.iter().sum::<u64>() + 32 * sequence.len() as u64
            }
        };
        let local = self.local(content).await?.local_bytes();
        let needed = total.saturating_sub(local);
        let available = self.available()?;
        if needed > available {
            return Err(Error::Full {
                content,
                needed,
                available,
            });
        }
        self.remote()
            .fetch(connection, content)
            .complete()
            .await
            .map_err(fetch)?;
        Ok(())
    }

    /// Returns once `peer`, dialled with `endpoint`, holds `content` whole, as iroh-blobs' observe
    /// request reports each blob. A hash sequence's hashes are read from this store. The
    /// observation of this store's own blob is iroh-blobs', `blobs().observe`.
    ///
    /// The future stays pending while `peer` lacks a blob; the caller bounds it.
    ///
    /// # Errors
    ///
    /// [`Error::Store`] when this store lacks the hash sequence `content` names or holds other
    /// than whole hashes there, [`Error::Connect`] when `peer` is unreachable, and
    /// [`Error::Observe`] when an observation fails.
    pub async fn observe(
        &self,
        content: impl Into<HashAndFormat>,
        endpoint: &Endpoint,
        peer: EndpointId,
    ) -> Result<()> {
        let content = content.into();
        let mut blobs = BTreeSet::from([content.hash]);
        if content.format.is_hash_seq() {
            let sequence = HashSeq::try_from(self.get_bytes(content.hash).await?)
                .map_err(iroh_blobs::api::Error::other)?;
            blobs.extend(sequence);
        }
        let connection = endpoint
            .connect(peer, ALPN)
            .await
            .map_err(|source| Error::Connect {
                provider: peer,
                source,
            })?;
        let remote = self.remote();
        try_join_all(
            blobs
                .into_iter()
                .map(|blob| held(remote, connection.clone(), blob)),
        )
        .await
        .map_err(|source| Error::Observe {
            content,
            provider: peer,
            source,
        })?;
        Ok(())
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
        format!("expected the observation of {hash} to last until the peer holds it"),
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
        let (runs, started) = unbounded_channel::<()>();
        let gc = GcConfig {
            interval: INTERVAL,
            add_protected: Some(Arc::new(move |_| {
                runs.send(()).ok();
                Box::pin(future::ready(ProtectOutcome::Continue))
            })),
        };
        let store = Store::open_with(dir, gc).await.expect("a store");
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
        let store = Store::memory();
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
        let store = Store::memory();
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

    // A push into the store is refused before a byte of it is written: the pusher's stream is
    // stopped past its first window, and the store lacks the blob.
    #[tokio::test(flavor = "multi_thread")]
    async fn store_refuses_a_push() {
        let lookup = MemoryLookup::new();
        let store = Store::memory();
        let host = endpoint(1, &lookup).await;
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
