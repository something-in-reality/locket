//! The store between consumers that hold no nix store: a file moves from one store to another
//! and outlives its publisher, and a store that was killed fetches again what its files lack.
//! Each store is served on an iroh endpoint on loopback with relays disabled.

use std::path::{Path, PathBuf};
use std::time::Duration;

use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::{ProtocolHandler, Router};
use iroh::{Endpoint, RelayMode, SecretKey};
use iroh_blobs::get::request::get_blob;
use iroh_blobs::hashseq::HashSeq;
use iroh_blobs::{BlobFormat, Hash, HashAndFormat};
use object::{Error, Prefix, Store};
use tempfile::TempDir;

/// The prefix the stores tag under: a consumer's own.
const MODELS: Prefix = Prefix::from_static("model");

/// The size of the file a store publishes: a model's, hundreds of megabytes.
const FILE: usize = 300 << 20;

/// Returns `size` bytes of the keyed BLAKE3 output stream of `seed`.
fn generate(seed: u8, size: usize) -> Vec<u8> {
    let mut bytes = vec![0; size];
    blake3::Hasher::new_keyed(&[seed; 32])
        .finalize_xof()
        .fill(&mut bytes);
    bytes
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

// A publisher adds a file of 300 MiB to its store and serves it. A second store tags the file
// under its own prefix and fetches it, which the publisher observes. The publisher's store is
// then deleted, the second store is shut down and opened again, and it exports the file whole.
#[tokio::test(flavor = "multi_thread")]
async fn file_moves_between_stores_and_outlives_its_publisher() {
    let (_files, files) = directory();
    let published = files.join("model.bin");
    let bytes = generate(7, FILE);
    let expected = blake3::hash(&bytes);
    tokio::fs::write(&published, &bytes).await.expect("a file");
    drop(bytes);

    let lookup = MemoryLookup::new();
    let publisher = endpoint(1, &lookup).await;
    let (publisher_dir, publisher_root) = directory();
    let publisher_store = Store::open(&publisher_root, &publisher, None)
        .await
        .expect("a store");
    let held = publisher_store
        .add_path(&published)
        .temp_tag()
        .await
        .expect("the file added");
    let model = held.hash();
    assert_eq!(model.as_bytes(), expected.as_bytes());
    let publisher_router = Router::builder(publisher.clone())
        .accept(object::ALPN, publisher_store.clone())
        .spawn();

    let (_keeper_dir, keeper_root) = directory();
    let keeper = endpoint(2, &lookup).await;
    let keeper_store = Store::open(&keeper_root, &keeper, None)
        .await
        .expect("a store");
    let keeper_router = Router::builder(keeper.clone())
        .accept(object::ALPN, keeper_store.clone())
        .spawn();
    let observed = tokio::spawn({
        let (store, keeper) = (publisher_store.clone(), keeper.id());
        async move { store.await_completion(model, keeper).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!observed.is_finished(), "observed before the fetch");
    keeper_store
        .tag(&MODELS, [model])
        .await
        .expect("the file tagged");
    keeper_store
        .fetch(model, [keeper.id(), publisher.id()])
        .await
        .expect("the file fetched");
    tokio::time::timeout(Duration::from_secs(60), observed)
        .await
        .expect("observed in time")
        .expect("the observation runs")
        .expect("the second store holds the file");

    drop(held);
    publisher_router.shutdown().await.expect("the router stops");
    drop(publisher_store);
    drop(publisher_dir);
    keeper_router.shutdown().await.expect("the router stops");
    drop(keeper_store);

    let keeper_store = Store::open(&keeper_root, &keeper, None)
        .await
        .expect("the store again");
    keeper_store
        .fetch(model, [])
        .await
        .expect("the store holds the file whole");
    let exported = files.join("exported.bin");
    keeper_store
        .export(model, &exported)
        .await
        .expect("the file exported");
    let read = tokio::fs::read(&exported).await.expect("the exported file");
    assert_eq!(blake3::hash(&read), expected);
    ProtocolHandler::shutdown(&keeper_store).await;
}

// An observation outlives its peer's restart: the keeper's process stops while it lacks the
// file, and the keeper comes back under the same key, fetches the file, and the publisher's
// observation, which dials it again, completes.
#[tokio::test(flavor = "multi_thread")]
async fn an_observation_outlives_its_peers_restart() {
    let lookup = MemoryLookup::new();
    let publisher = endpoint(1, &lookup).await;
    let publisher_store = Store::memory(&publisher);
    let held = publisher_store
        .add_bytes(generate(3, 1 << 20))
        .temp_tag()
        .await
        .expect("the file added");
    let file = held.hash();
    let publisher_router = Router::builder(publisher.clone())
        .accept(object::ALPN, publisher_store.clone())
        .spawn();

    let keeper = endpoint(2, &lookup).await;
    let keeper_router = Router::builder(keeper.clone())
        .accept(object::ALPN, Store::memory(&keeper))
        .spawn();
    let observed = tokio::spawn({
        let (store, keeper) = (publisher_store.clone(), keeper.id());
        async move { store.await_completion(file, keeper).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!observed.is_finished(), "observed before the fetch");
    keeper_router.shutdown().await.expect("the router stops");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !observed.is_finished(),
        "the observation ended with its peer"
    );

    let keeper = endpoint(2, &lookup).await;
    let keeper_store = Store::memory(&keeper);
    let keeper_router = Router::builder(keeper.clone())
        .accept(object::ALPN, keeper_store.clone())
        .spawn();
    keeper_store
        .fetch(file, [publisher.id()])
        .await
        .expect("the file fetched");
    tokio::time::timeout(Duration::from_secs(30), observed)
        .await
        .expect("observed in time")
        .expect("the observation runs")
        .expect("the restarted keeper holds the file");
    drop(held);
    keeper_router.shutdown().await.expect("the router stops");
    publisher_router.shutdown().await.expect("the router stops");
}

// A store observing its own endpoint answers from itself, dialling nothing: the observation
// stays pending while the store lacks the blob and completes once it holds it whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_store_answers_its_own_observation() {
    let host = endpoint(1, &MemoryLookup::new()).await;
    let store = Store::memory(&host);
    let blob = generate(4, 1 << 20);
    let observed = tokio::spawn({
        let (store, own) = (store.clone(), host.id());
        async move { store.await_completion(Hash::new(&blob), own).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!observed.is_finished(), "observed before the store held it");
    let _held = store
        .add_bytes(generate(4, 1 << 20))
        .temp_tag()
        .await
        .expect("the blob added");
    tokio::time::timeout(Duration::from_secs(30), observed)
        .await
        .expect("observed in time")
        .expect("the observation runs")
        .expect("the store holds the blob");
}

// Content a store lacks has no provider when the list names its own endpoint alone, and the
// store dials nothing.
#[tokio::test(flavor = "multi_thread")]
async fn fetch_without_another_provider_is_refused() {
    let lookup = MemoryLookup::new();
    let host = endpoint(1, &lookup).await;
    let content = HashAndFormat::hash_seq(Hash::new(b"lacking"));
    let fetched = Store::memory(&host).fetch(content, [host.id()]).await;
    assert!(
        matches!(fetched, Err(Error::NoProvider { content: lacking }) if lacking == content),
        "{fetched:?}"
    );
}

/// Collects the message of each event at `info` and above, the levels a host's journal receives.
#[derive(Clone, Default)]
struct Messages(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl tracing::field::Visit for Messages {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let mut messages = self.0.lock().expect("the messages");
            messages.push(format!("{value:?}"));
        }
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Messages {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if *event.metadata().level() <= tracing::Level::INFO {
            event.record(&mut self.clone());
        }
    }
}

// A store shut down while a peer fetches from it ends the get before it closes, so the get never
// reads a closed store and the store reports no failure of its own. The fetch ends unfinished.
#[tokio::test]
async fn a_store_stopped_during_a_get_closes_after_it() {
    use futures_util::StreamExt as _;
    use iroh_blobs::api::remote::GetProgressItem;
    use tracing_subscriber::layer::SubscriberExt as _;

    let messages = Messages::default();
    let subscriber = tracing_subscriber::registry().with(messages.clone());
    // The runtime is the test's thread alone, so every task's events reach `messages`.
    let _default = tracing::subscriber::set_default(subscriber);

    let lookup = MemoryLookup::new();
    let publisher = endpoint(1, &lookup).await;
    let store = Store::memory(&publisher);
    // A sequence of many blobs, so the get reads the store again for each.
    let mut held = Vec::new();
    for seed in 0..=255 {
        let blob = store.add_bytes(generate(seed, 64 << 10));
        held.push(blob.temp_tag().await.expect("a blob"));
    }
    let sequence: HashSeq = held.iter().map(|held| held.hash()).collect();
    let root = store
        .add_bytes_with_opts((sequence.into_inner(), BlobFormat::HashSeq))
        .temp_tag()
        .await
        .expect("a hash sequence");
    let router = Router::builder(publisher.clone())
        .accept(object::ALPN, store.clone())
        .spawn();

    let fetcher = endpoint(2, &lookup).await;
    let connection = fetcher
        .connect(publisher.id(), object::ALPN)
        .await
        .expect("a connection");
    let fetched = Store::memory(&fetcher);
    let mut progress = std::pin::pin!(
        fetched
            .remote()
            .fetch(connection, HashAndFormat::hash_seq(root.hash()))
            .stream()
    );
    let first = progress.next().await;
    assert!(
        matches!(first, Some(GetProgressItem::Progress(_))),
        "{first:?}"
    );
    // The router shuts its protocols down before it closes the endpoint.
    ProtocolHandler::shutdown(&store).await;
    let mut last = None;
    while let Some(item) = progress.next().await {
        last = Some(item);
    }
    assert!(matches!(last, Some(GetProgressItem::Error(_))), "{last:?}");
    router.shutdown().await.expect("the router stops");
    let messages = messages.0.lock().expect("the messages");
    let failed: Vec<_> = messages
        .iter()
        .filter(|message| message.contains("request failed"))
        .collect();
    assert!(failed.is_empty(), "{failed:?}");
}

/// Copies the directory `from` to `to`, file by file.
fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("a directory");
    for entry in std::fs::read_dir(from).expect("a directory") {
        let entry = entry.expect("an entry");
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).expect("a file copied");
        }
    }
}

// An on-disk store that is not shut down, as a killed process leaves it: its directory is copied
// while the store is open, right after a fetch of a hash sequence. The store opened on the copy
// says that it was not shut down, at a level a host's journal receives, reports no more of the
// sequence than it holds, and after a fetch serves every blob of it.
#[tokio::test(flavor = "multi_thread")]
async fn store_that_was_not_shut_down_says_so_and_fetches_again() {
    use tracing_subscriber::layer::SubscriberExt as _;

    let messages = Messages::default();
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(messages.clone()))
        .expect("the test's subscriber");

    let lookup = MemoryLookup::new();
    let publisher = endpoint(1, &lookup).await;
    let publisher_store = Store::memory(&publisher);
    let mut held = Vec::new();
    for seed in [1, 2] {
        let blob = publisher_store.add_bytes(generate(seed, 64 << 10));
        held.push(blob.temp_tag().await.expect("a blob"));
    }
    let sequence: HashSeq = held.iter().map(|held| held.hash()).collect();
    let root = publisher_store
        .add_bytes_with_opts((sequence.into_inner(), BlobFormat::HashSeq))
        .temp_tag()
        .await
        .expect("a hash sequence");
    let content = HashAndFormat::hash_seq(root.hash());
    let publisher_router = Router::builder(publisher.clone())
        .accept(object::ALPN, publisher_store.clone())
        .spawn();

    let (_keeper_dir, keeper_root) = directory();
    let keeper = endpoint(2, &lookup).await;
    let running = Store::open(keeper_root.join("running"), &keeper, None)
        .await
        .expect("a store");
    running.tag(&MODELS, [content]).await.expect("tagged");
    running
        .fetch(content, [publisher.id()])
        .await
        .expect("the sequence fetched");
    copy(&keeper_root.join("running"), &keeper_root.join("killed"));

    let store = Store::open(keeper_root.join("killed"), &keeper, None)
        .await
        .expect("the store again");
    let said = messages.0.lock().expect("the messages").clone();
    assert!(
        said.iter()
            .any(|message| message.contains("not shut down cleanly")),
        "{said:?}"
    );
    store
        .fetch(content, [publisher.id()])
        .await
        .expect("the sequence fetched again");
    let keeper_router = Router::builder(keeper.clone())
        .accept(object::ALPN, store)
        .spawn();
    let reader = endpoint(3, &lookup).await;
    let connection = reader
        .connect(keeper.id(), object::ALPN)
        .await
        .expect("a connection");
    let sequence = get_blob(connection.clone(), content.hash)
        .await
        .expect("the hash sequence");
    assert_eq!(sequence.len(), 2 * 32);
    for hash in sequence.chunks(32) {
        let hash = Hash::from_bytes(hash.try_into().expect("a hash"));
        let blob = get_blob(connection.clone(), hash).await.expect("a blob");
        assert_eq!(Hash::new(&blob), hash);
    }

    keeper_router.shutdown().await.expect("the router stops");
    publisher_router.shutdown().await.expect("the router stops");
}

// A fetch whose first provider is dead, an endpoint that bound its address and closed, fails
// over to the live provider after it, and holds the content within a few seconds.
#[tokio::test(flavor = "multi_thread")]
async fn fetch_fails_over_from_a_dead_provider() {
    let lookup = MemoryLookup::new();
    let dead = endpoint(9, &lookup).await;
    let dead_id = dead.id();
    dead.close().await;
    let publisher = endpoint(1, &lookup).await;
    let publisher_store = Store::memory(&publisher);
    let held = publisher_store
        .add_bytes(generate(3, 64 << 10))
        .temp_tag()
        .await
        .expect("a blob");
    let content = HashAndFormat::raw(held.hash());
    let _router = Router::builder(publisher.clone())
        .accept(object::ALPN, publisher_store.clone())
        .spawn();

    let keeper = endpoint(2, &lookup).await;
    let store = Store::memory(&keeper);
    store.tag(&MODELS, [content]).await.expect("tagged");
    let started = std::time::Instant::now();
    store
        .fetch(content, [dead_id, publisher.id()])
        .await
        .expect("the content fetched from the live provider");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

// A fetch whose one provider is not yet reachable, an endpoint no address is known for, fails
// with `Unserved`, the refusal a caller tries again; once the provider is reachable it fetches.
#[tokio::test(flavor = "multi_thread")]
async fn fetch_from_a_provider_not_yet_reachable_is_unserved() {
    let publisher_lookup = MemoryLookup::new();
    let publisher = endpoint(1, &publisher_lookup).await;
    let publisher_store = Store::memory(&publisher);
    let held = publisher_store
        .add_bytes(generate(4, 64 << 10))
        .temp_tag()
        .await
        .expect("a blob");
    let content = HashAndFormat::raw(held.hash());
    let _router = Router::builder(publisher.clone())
        .accept(object::ALPN, publisher_store.clone())
        .spawn();

    let lookup = MemoryLookup::new();
    let keeper = endpoint(2, &lookup).await;
    let store = Store::memory(&keeper);
    store.tag(&MODELS, [content]).await.expect("tagged");
    let refused = store.fetch(content, [publisher.id()]).await;
    assert!(
        matches!(refused, Err(Error::Unserved { .. })),
        "{refused:?}"
    );
    lookup.add_endpoint_info(publisher.addr());
    store
        .fetch(content, [publisher.id()])
        .await
        .expect("the content fetched once the provider is reachable");
}
