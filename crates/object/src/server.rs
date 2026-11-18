//! The blob store a host holds closures in: [`Store`], on disk or in memory, which adds a closure
//! from nix's store, tags the closures it is given, fetches the ones it lacks,
//! observes when a peer holds one, installs one from itself, and serves them, routed on
//! [`ALPN`](crate::ALPN).

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt as _;
use futures_util::future::try_join_all;
use identity::{EndpointId, Format as _};
use iroh::Endpoint;
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh_blobs::api::blobs::{AddBytesOptions, Bitfield};
use iroh_blobs::api::remote::{LocalInfo, Remote};
use iroh_blobs::api::{Tag, TempTag};
use iroh_blobs::get::request::get_hash_seq_and_sizes;
use iroh_blobs::hashseq::HashSeq;
use iroh_blobs::protocol::ObserveRequest;
use iroh_blobs::provider::events::{EventMask, EventSender, ObserveMode};
use iroh_blobs::store::GcConfig;
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::store::fs::options::Options;
use iroh_blobs::store::mem::MemStore;
use iroh_blobs::{ALPN, BlobFormat, BlobsProtocol, Hash};
use nix::{Daemon, StorePath};
use tokio::io::AsyncRead;
use tokio_util::io::ReaderStream;
use tracing::warn;

use crate::closure::{self, Closure, Metadata, Source};
use crate::error::{Error, Result};

/// How often an on-disk store collects the blobs nothing holds.
const COLLECT: Duration = Duration::from_hours(1);

/// The prefix of every tag [`Store::tag`] holds a closure under.
const TAG: &str = "closure/";

/// The length of the pipe a NAR crosses from the daemon into the store.
const PIPE: usize = 64 * 1024;

/// The requests the store serves: iroh-blobs' defaults, which refuse a push, and observe requests,
/// which [`Store::observe`] makes of a peer. Every mode sends no event.
const EVENTS: EventMask = EventMask {
    observe: ObserveMode::None,
    ..EventMask::DEFAULT
};

/// The longest hash sequence the store reads the sizes of: 32 bytes for each of a million paths.
const SEQUENCE: u64 = 32 << 20;

/// The blob store a host holds closures in, and the iroh-blobs protocol that serves them.
///
/// [`Store::open`] opens one on disk and [`Store::memory`] makes one in memory. [`Store::add`]
/// adds the closure of a store path from nix's store, [`Store::tag`] holds exactly the closures
/// it is given under tags, [`Store::fetch`] fetches a closure the store lacks from its providers,
/// [`Store::observe`] returns once a peer holds a closure, and [`Store::install`] adds a closure
/// to nix's store through the store. An on-disk store collects every blob that no tag holds, hourly.
///
/// As a protocol handler the store serves what it holds to every endpoint the host admits and
/// refuses every push, iroh-blobs' default, so blobs enter it by [`Store::add`] and
/// [`Store::fetch`] alone. The router's shutdown writes what the store holds in memory to disk and
/// closes it.
///
/// # Examples
///
/// An object host, tagging and fetching the closures the log references:
///
/// ```no_run
/// use std::collections::BTreeSet;
///
/// use identity::EndpointId;
/// use iroh::Endpoint;
/// use iroh::protocol::Router;
/// use object::Closure;
/// use object::server::Store;
///
/// # async fn hold(endpoint: Endpoint, referenced: BTreeSet<Closure>, providers: Vec<EndpointId>) -> object::Result<()> {
/// let store = Store::open("/var/lib/belmont/blobs").await?;
/// let router = Router::builder(endpoint.clone()).accept(object::ALPN, store.clone()).spawn();
/// store.tag(&referenced).await?;
/// for closure in &referenced {
///     store.fetch(*closure, &endpoint, providers.iter().copied()).await?;
/// }
/// # Ok(())
/// # }
/// ```
///
/// `belmont apply` serves the closure of a system's derivation from memory until an object host
/// holds it:
///
/// ```no_run
/// use identity::EndpointId;
/// use iroh::Endpoint;
/// use iroh::protocol::Router;
/// use nix::{Daemon, StorePath};
/// use object::Closure;
/// use object::server::Store;
///
/// # async fn publish(endpoint: Endpoint, drv_path: StorePath, object: EndpointId) -> object::Result<Closure> {
/// let store = Store::memory();
/// let router = Router::builder(endpoint.clone()).accept(object::ALPN, store.clone()).spawn();
/// let held = store.add(&drv_path, &mut Daemon::connect().await?).await?;
/// let closure = Closure::from(held.hash());
/// // Append the record that names `closure`, then:
/// store.observe(closure, &endpoint, object).await?;
/// # Ok(closure)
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

    /// Returns a store that holds its blobs in memory, without a collector: a closure it adds
    /// stays while the temporary tag that holds it lives, or while [`Store::tag`] tags it.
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

    /// Adds the closure of `store_path` from the store `daemon` holds: its metadata, then each
    /// path's NAR, as each streams from the daemon, then the hash sequence over them all. Returns
    /// the temporary tag that holds the closure, whose hash is the closure's.
    ///
    /// Equal closures add as equal hash sequences. The closure stays while the tag lives, or while
    /// [`Store::tag`] tags it.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`] when the daemon fails to read the closure, and [`Error::Store`] when the
    /// store fails to take a blob.
    pub async fn add(&self, store_path: &StorePath, daemon: &mut Daemon) -> Result<TempTag> {
        let metadata = Metadata(store_path.closure(daemon).await?);
        let mut held = vec![
            self.protocol
                .add_bytes(metadata.encode())
                .temp_tag()
                .await?,
        ];
        for path_info in &metadata.0 {
            let (nar, sink) = tokio::io::simplex(PIPE);
            let add = async {
                self.protocol
                    .add_stream(ReaderStream::new(nar))
                    .await
                    .temp_tag()
                    .await
            };
            let (added, sent) = tokio::join!(add, daemon.nar_from_path(path_info, sink));
            sent?;
            held.push(added?);
        }
        let sequence: HashSeq = held.iter().map(TempTag::hash).collect();
        let options = AddBytesOptions {
            data: sequence.into_inner(),
            format: BlobFormat::HashSeq,
        };
        Ok(self
            .protocol
            .add_bytes_with_opts(options)
            .temp_tag()
            .await?)
    }

    /// Tags exactly `closures`, each under the tag `closure/<hash>`: tags each closure that
    /// lacks its tag, then removes every other tag under that prefix, so the collector takes what
    /// no closure holds. Tags outside the prefix stay.
    ///
    /// The tags of an on-disk store persist across a restart. An object host tags a closure before
    /// it fetches it, so a closure it fetches is never untagged.
    ///
    /// # Errors
    ///
    /// [`Error::Store`] when the store fails to list or write a tag.
    pub async fn tag(&self, closures: &BTreeSet<Closure>) -> Result<()> {
        let wanted: BTreeMap<Tag, Closure> = closures
            .iter()
            .map(|closure| (Tag::from(format!("{TAG}{closure}")), *closure))
            .collect();
        let tags = self.protocol.tags();
        let mut held = BTreeSet::new();
        let mut listed = tags.list_prefix(TAG).await?;
        while let Some(tag) = listed.next().await {
            held.insert(tag?.name);
        }
        for (name, closure) in &wanted {
            if !held.contains(name) {
                tags.set(name, *closure).await?;
            }
        }
        for name in held {
            if !wanted.contains_key(&name) {
                tags.delete(name).await?;
            }
        }
        Ok(())
    }

    /// Fetches `closure` whole when the store lacks any of it, from the first of `providers` that
    /// serves it, each dialled with `endpoint`. `endpoint`'s own id is left out of `providers`.
    ///
    /// A fetch reads the closure's size first, and a disk without room for the bytes it lacks
    /// refuses it before anything is written.
    ///
    /// # Errors
    ///
    /// [`Error::Full`] when the disk lacks room, [`Error::NoProvider`] when `providers` holds no
    /// id but `endpoint`'s, [`Error::Connect`] and [`Error::Fetch`] when no provider serves the
    /// closure, the last provider's refusal, and [`Error::Store`] when the store fails.
    pub async fn fetch(
        &self,
        closure: Closure,
        endpoint: &Endpoint,
        providers: impl IntoIterator<Item = EndpointId>,
    ) -> Result<()> {
        let _held = self.protocol.tags().temp_tag(closure).await?;
        if self.local(closure).await?.is_complete() {
            return Ok(());
        }
        let mut refusal = None;
        for provider in closure::others(endpoint, providers) {
            match self.fetch_from(closure, endpoint, provider).await {
                Ok(()) => return Ok(()),
                Err(error @ Error::Full { .. }) => return Err(error),
                Err(error) => refusal = Some(error),
            }
        }
        Err(refusal.unwrap_or(Error::NoProvider { closure }))
    }

    /// Fetches `closure` from `provider`, once the disk holds room for the bytes the store lacks.
    async fn fetch_from(
        &self,
        closure: Closure,
        endpoint: &Endpoint,
        provider: EndpointId,
    ) -> Result<()> {
        let connection = endpoint
            .connect(provider, ALPN)
            .await
            .map_err(|source| Error::Connect { provider, source })?;
        let fetch = |source| Error::Fetch {
            closure,
            provider,
            source: Box::new(source),
        };
        let (sequence, sizes) =
            get_hash_seq_and_sizes(&connection, &closure.into(), SEQUENCE, None)
                .await
                .map_err(fetch)?;
        let local = self.local(closure).await?.local_bytes();
        let total = sizes.iter().sum::<u64>() + 32 * sequence.len() as u64;
        let needed = total.saturating_sub(local);
        let available = self.available()?;
        if needed > available {
            return Err(Error::Full {
                closure,
                needed,
                available,
            });
        }
        self.protocol
            .remote()
            .fetch(connection, closure)
            .complete()
            .await
            .map_err(fetch)?;
        Ok(())
    }

    /// Returns once `peer`, dialled with `endpoint`, holds every blob of `closure`, as iroh-blobs'
    /// observe request reports each blob. The closure's hashes are read from this store.
    ///
    /// The future stays pending while `peer` lacks a blob; the caller bounds it.
    ///
    /// # Errors
    ///
    /// [`Error::Store`] when this store lacks the closure's hash sequence, [`Error::Layout`] when
    /// the sequence departs from its layout, [`Error::Connect`] when `peer` is unreachable, and
    /// [`Error::Observe`] when an observation fails.
    pub async fn observe(
        &self,
        closure: Closure,
        endpoint: &Endpoint,
        peer: EndpointId,
    ) -> Result<()> {
        let (metadata, nars) = closure.layout(self.protocol.get_bytes(closure).await?)?;
        let blobs: BTreeSet<Hash> = [closure.into(), metadata].into_iter().chain(nars).collect();
        let connection = endpoint
            .connect(peer, ALPN)
            .await
            .map_err(|source| Error::Connect {
                provider: peer,
                source,
            })?;
        let remote = self.protocol.remote();
        try_join_all(
            blobs
                .into_iter()
                .map(|blob| held(remote, connection.clone(), blob)),
        )
        .await
        .map_err(|source| Error::Observe {
            closure,
            provider: peer,
            source,
        })?;
        Ok(())
    }

    /// Adds `closure` to the store `daemon` holds through this store: fetches it from `providers`
    /// when this store lacks any of it ([`Store::fetch`]), then adds each path the daemon's store
    /// lacks from this store's blobs, in process. When this store fails to fetch the closure or
    /// to read a blob of it, the paths still lacking are streamed from `providers`, as
    /// [`Closure::install`] adds them.
    ///
    /// # Errors
    ///
    /// What [`Closure::install`] returns, once this store and every provider have failed.
    pub async fn install(
        &self,
        closure: Closure,
        endpoint: &Endpoint,
        providers: impl IntoIterator<Item = EndpointId>,
        daemon: &mut Daemon,
    ) -> Result<()> {
        let providers: Vec<EndpointId> = providers.into_iter().collect();
        let held = async {
            self.fetch(closure, endpoint, providers.iter().copied())
                .await?;
            closure.install_from(self, daemon).await
        };
        let Err(error) = held.await else {
            return Ok(());
        };
        warn!(%closure, %error, "installing from the blob store; streaming from the providers");
        closure.install(endpoint, providers, daemon).await
    }

    /// Returns what the store holds of `closure`.
    async fn local(&self, closure: Closure) -> Result<LocalInfo> {
        self.protocol
            .remote()
            .local(closure)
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

impl Source for Store {
    async fn bytes(&self, hash: Hash) -> Result<Bytes> {
        Ok(self.protocol.get_bytes(hash).await?)
    }

    fn reader(&self, hash: Hash) -> impl AsyncRead + Unpin {
        self.protocol.reader(hash)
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

    use identity::SecretKey;
    use iroh::RelayMode;
    use iroh::address_lookup::memory::MemoryLookup;
    use iroh::endpoint::presets;
    use iroh::protocol::Router;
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

    /// Adds a hash sequence over `blobs` to `store`, and returns it as a closure with the hash of
    /// every blob it holds, each held by a temporary tag until the tags drop.
    async fn sequence(store: &Store, blobs: [&[u8]; 2]) -> (Closure, Vec<Hash>, Vec<TempTag>) {
        let mut held = Vec::new();
        for blob in blobs {
            held.push(
                store
                    .protocol
                    .add_slice(blob)
                    .temp_tag()
                    .await
                    .expect("a blob"),
            );
        }
        let sequence: HashSeq = held.iter().map(TempTag::hash).collect();
        let options = AddBytesOptions {
            data: sequence.into_inner(),
            format: BlobFormat::HashSeq,
        };
        let tag = store
            .protocol
            .add_bytes_with_opts(options)
            .temp_tag()
            .await
            .expect("a sequence");
        let hashes = held.iter().chain([&tag]).map(TempTag::hash).collect();
        held.push(tag);
        (Closure::from(held[2].hash()), hashes, held)
    }

    /// Returns whether `store` holds each of `hashes`.
    async fn holds(store: &Store, hashes: &[Hash]) -> Vec<bool> {
        let mut held = Vec::new();
        for hash in hashes {
            held.push(store.protocol.has(*hash).await.expect("the blob's status"));
        }
        held
    }

    // Tags persist across a restart, and once a tagging omits a closure, the collector takes its
    // every blob and spares the tagged closure.
    #[tokio::test(flavor = "multi_thread")]
    async fn collector_takes_what_tagging_omits() {
        let dir = tempfile::tempdir().expect("a directory");
        let (store, _started) = open(dir.path()).await;
        let (kept, kept_blobs, kept_tags) = sequence(&store, [b"kept", b"kept nar"]).await;
        let (omitted, omitted_blobs, omitted_tags) =
            sequence(&store, [b"omitted", b"omitted nar"]).await;
        store
            .tag(&BTreeSet::from([kept, omitted]))
            .await
            .expect("both kept");
        drop((kept_tags, omitted_tags));
        ProtocolHandler::shutdown(&store).await;

        let (store, mut started) = open(dir.path()).await;
        collected(&mut started).await;
        assert_eq!(holds(&store, &kept_blobs).await, [true; 3]);
        assert_eq!(holds(&store, &omitted_blobs).await, [true; 3]);

        store.tag(&BTreeSet::from([kept])).await.expect("one kept");
        collected(&mut started).await;
        assert_eq!(holds(&store, &kept_blobs).await, [true; 3]);
        assert_eq!(holds(&store, &omitted_blobs).await, [false; 3]);
    }

    // A tagging removes the closure tags it omits and leaves a tag another user of the store set.
    #[tokio::test(flavor = "multi_thread")]
    async fn tagging_holds_only_its_own_tags() {
        let store = Store::memory();
        let (kept, _, _held) = sequence(&store, [b"kept", b"kept nar"]).await;
        let tags = store.protocol.tags();
        tags.set("other", Hash::new(b"other")).await.expect("a tag");
        store.tag(&BTreeSet::from([kept])).await.expect("kept");
        store.tag(&BTreeSet::new()).await.expect("none kept");
        let mut names = Vec::new();
        let mut listed = tags.list().await.expect("the tags");
        while let Some(tag) = listed.next().await {
            names.push(tag.expect("a tag").name);
        }
        assert_eq!(names, [Tag::from("other")]);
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
        assert!(!store.protocol.has(hash).await.expect("the blob's status"));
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
