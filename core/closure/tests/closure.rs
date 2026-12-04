//! Closures from one store to another, in process, each nix store served by `nix daemon --stdio`
//! in a temporary directory, and each host an iroh endpoint on loopback with relays disabled.
//!
//! A system's closure moves from a builder to a store host and installs on a host without a
//! blob store. The closure of a path with no references, as a source is, moves by pull from a
//! process's store in memory to a store host, which installs it from itself.

use std::path::PathBuf;
use std::time::Duration;

use blob::Store;
use closure::Error;
use control::Closure;
use identity::{EndpointId, SecretKey};
use net::{Endpoint, Loopback};
use nix::test_utils::{self, TempStore};
use nix::{Daemon, FileSystemObject, PathInfo, StorePath, Tree};
use tempfile::TempDir;

/// Returns what a `Declaration` naming `closure` names for a store to keep: the closure,
/// provided by `provider`.
fn kept(closure: Closure, provider: EndpointId) -> blob::Kept {
    let mut kept = blob::Kept::default();
    let topic = log::Topic::from_static("declaration");
    kept.insert(topic, "host", closure.content(), provider);
    kept
}

/// Returns a new directory and its canonical path, the root a blob store takes.
fn directory() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("a directory");
    let root = dir.path().canonicalize().expect("the directory's path");
    (dir, root)
}

/// Adds a file holding `contents` to the store `daemon` holds, and returns what the store
/// records of it: a path with no references.
async fn file(daemon: &mut Daemon, contents: &str) -> PathInfo {
    let tree = Tree::add(daemon, &FileSystemObject::regular(contents))
        .await
        .expect("the file");
    let queried = daemon.query_path_info(tree.store_path()).await;
    queried.expect("the query").expect("the path")
}

/// Adds a file to the store `daemon` holds, and a path of other contents that refers to it, and
/// returns the referring path.
async fn referrer(daemon: &mut Daemon) -> StorePath {
    let referred = file(daemon, "hello").await;
    let contents = FileSystemObject::regular("refers to hello");
    test_utils::referrer(daemon, &contents, &referred.store_path)
        .await
        .store_path
}

/// Binds an endpoint under the key of `seed` on `network`.
async fn endpoint(seed: u8, network: &Loopback) -> Endpoint {
    let builder = net::Builder::new(SecretKey::from_bytes(&[seed; 32]), None).loopback(network);
    builder.admit(net::Open).bind().await.expect("an endpoint")
}

// The closure of a path holds it and the path it refers to; the store host keeps it, then
// fetches it from the builder; and the closure installs into an empty store with every path the
// builder's store records, the referred path first, its progress rising from none of the closure's
// NAR size to all of it.
#[tokio::test(flavor = "multi_thread")]
async fn closure_installs_from_a_store_host() {
    let mut builder_nix = TempStore::new().await;
    let store_path = referrer(&mut builder_nix.daemon).await;
    let path_infos = store_path
        .closure(&mut builder_nix.daemon)
        .await
        .expect("the closure");
    assert_eq!(path_infos.len(), 2);

    let lookup = Loopback::default();
    let (_builder_dir, builder_root) = directory();
    let builder = endpoint(1, &lookup).await;
    let builder_store = Store::open(&builder_root, &builder).await.expect("a store");
    let (closure, held) = closure::add(&builder_store, &store_path, &mut builder_nix.daemon)
        .await
        .expect("the closure");
    let content = closure.content();
    builder_store
        .keep(&kept(closure, builder.id()))
        .await
        .expect("the closure kept");
    drop(held);
    let builder_router = builder
        .router()
        .accept(blob::ALPN, builder_store.clone())
        .spawn();

    let (_object_dir, store_root) = directory();
    let store = endpoint(2, &lookup).await;
    let store_blobs = Store::open(&store_root, &store).await.expect("a store");
    let store_router = store
        .router()
        .accept(blob::ALPN, store_blobs.clone())
        .spawn();
    store_blobs
        .keep(&kept(closure, builder.id()))
        .await
        .expect("the closure kept");
    store_blobs
        .fetch(content, [store.id(), builder.id()])
        .await
        .expect("the closure fetched");

    let mut host_nix = TempStore::new().await;
    let host = endpoint(3, &lookup).await;
    let mut reported = Vec::new();
    let progress = |held, total| reported.push((held, total));
    closure::install(
        closure,
        None,
        &host,
        [store.id()],
        &mut host_nix.daemon,
        progress,
    )
    .await
    .expect("the closure installed");
    let total: u64 = path_infos.iter().map(|path_info| path_info.nar_size).sum();
    assert_eq!(reported.first(), Some(&(0, total)));
    assert_eq!(reported.last(), Some(&(total, total)));
    assert!(reported.is_sorted(), "{reported:?}");
    assert!(reported.iter().all(|(_, of)| *of == total), "{reported:?}");
    for path_info in &path_infos {
        let copied = host_nix
            .daemon
            .query_path_info(&path_info.store_path)
            .await
            .expect("the query");
        assert_eq!(copied.as_ref(), Some(path_info));
    }
    closure::install(
        closure,
        None,
        &host,
        [store.id()],
        &mut host_nix.daemon,
        |_, _| {},
    )
    .await
    .expect("an installed closure installs again");

    builder_router.shutdown().await.expect("the router stops");
    store_router.shutdown().await.expect("the router stops");
}

// A source installed from a closure keeps the content address its store records, and a path
// without one keeps none, so the installing store copies each on as nix copies a source.
#[tokio::test(flavor = "multi_thread")]
async fn installed_paths_keep_their_content_address() {
    let mut builder_nix = TempStore::new().await;
    let store_path = referrer(&mut builder_nix.daemon).await;
    let path_infos = store_path
        .closure(&mut builder_nix.daemon)
        .await
        .expect("the closure");
    let addressed = |path_infos: &[PathInfo]| -> Vec<bool> {
        path_infos.iter().map(|info| info.ca.is_some()).collect()
    };
    assert_eq!(
        addressed(&path_infos),
        [true, false],
        "a source, then its referrer"
    );

    let lookup = Loopback::default();
    let builder = endpoint(1, &lookup).await;
    let builder_store = Store::memory(&builder);
    let (closure, _held) = closure::add(&builder_store, &store_path, &mut builder_nix.daemon)
        .await
        .expect("the closure");
    let builder_router = builder
        .router()
        .accept(blob::ALPN, builder_store.clone())
        .spawn();

    let mut host_nix = TempStore::new().await;
    let host = endpoint(2, &lookup).await;
    closure::install(
        closure,
        None,
        &host,
        [builder.id()],
        &mut host_nix.daemon,
        |_, _| {},
    )
    .await
    .expect("the closure installed");
    let mut copied = Vec::new();
    for path_info in &path_infos {
        let queried = host_nix.daemon.query_path_info(&path_info.store_path).await;
        copied.push(queried.expect("the query").expect("the path"));
    }
    assert_eq!(copied, path_infos);

    builder_router.shutdown().await.expect("the router stops");
}

// An on-disk store whose files of a closure are gone still reports the closure whole; installing
// through it fails to read the blob, without waiting, and streams the path from a provider.
#[tokio::test(flavor = "multi_thread")]
async fn closure_installs_from_a_provider_when_the_store_fails_to_read_it() {
    let mut builder_nix = TempStore::new().await;
    let path_info = file(&mut builder_nix.daemon, &"x".repeat(32 * 1024)).await;
    let store_path = path_info.store_path.clone();

    let lookup = Loopback::default();
    let builder = endpoint(1, &lookup).await;
    let builder_store = Store::memory(&builder);
    let (closure, _held) = closure::add(&builder_store, &store_path, &mut builder_nix.daemon)
        .await
        .expect("the closure");
    let content = closure.content();
    let builder_router = builder
        .router()
        .accept(blob::ALPN, builder_store.clone())
        .spawn();

    let (_object_dir, store_root) = directory();
    let store = endpoint(2, &lookup).await;
    let store_blobs = Store::open(&store_root, &store).await.expect("a store");
    store_blobs
        .keep(&kept(closure, builder.id()))
        .await
        .expect("the closure kept");
    store_blobs
        .fetch(content, [builder.id()])
        .await
        .expect("the closure fetched");
    iroh::protocol::ProtocolHandler::shutdown(&store_blobs).await;
    drop(store_blobs);
    let mut removed = 0;
    let mut directories = vec![store_root.clone()];
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(directory).expect("a directory") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                directories.push(path);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "data")
            {
                std::fs::remove_file(path).expect("a data file removed");
                removed += 1;
            }
        }
    }
    assert_eq!(removed, 1, "the NAR's data file");

    let store_blobs = Store::open(&store_root, &store)
        .await
        .expect("the store again");
    let mut object_nix = TempStore::new().await;
    let install = closure::install(
        closure,
        Some(&store_blobs),
        &store,
        [builder.id()],
        &mut object_nix.daemon,
        |_, _| {},
    );
    tokio::time::timeout(Duration::from_secs(60), install)
        .await
        .expect("the installation ends")
        .expect("the closure installed from the provider");
    let copied = object_nix
        .daemon
        .query_path_info(&store_path)
        .await
        .expect("the query");
    assert_eq!(copied.as_ref(), Some(&path_info));

    builder_router.shutdown().await.expect("the router stops");
}

// A provider that holds a closure's metadata and its first NAR alone fails part way: the paths it
// added stay, the next provider adds the rest over the same connection to the daemon, and the
// store holds every path.
#[tokio::test(flavor = "multi_thread")]
async fn closure_installs_from_the_next_provider_after_one_fails_part_way() {
    use iroh_blobs::get::request::get_blob;
    use iroh_blobs::store::mem::MemStore;
    use iroh_blobs::{BlobFormat, BlobsProtocol, Hash};

    let mut builder_nix = TempStore::new().await;
    let store_path = referrer(&mut builder_nix.daemon).await;
    let path_infos = store_path
        .closure(&mut builder_nix.daemon)
        .await
        .expect("the closure");

    let lookup = Loopback::default();
    let whole = endpoint(1, &lookup).await;
    let whole_store = Store::memory(&whole);
    let (closure, _held) = closure::add(&whole_store, &store_path, &mut builder_nix.daemon)
        .await
        .expect("the closure");
    let content = closure.content();
    let whole_router = whole
        .router()
        .accept(blob::ALPN, whole_store.clone())
        .spawn();

    let host = endpoint(3, &lookup).await;
    let connection = host
        .connect(whole.id(), &blob::ALPN)
        .await
        .expect("a connection");
    let blob = async |hash: Hash| get_blob(connection.clone(), hash).await.expect("a blob");
    let sequence = blob(content.hash).await;
    let part_store = MemStore::new();
    let mut part_held = Vec::new();
    for hash in sequence.chunks(32).take(2) {
        let hash = Hash::from_bytes(hash.try_into().expect("a hash"));
        part_held.push(part_store.add_bytes(blob(hash).await).temp_tag().await);
    }
    let sequence = part_store.add_bytes_with_opts((sequence, BlobFormat::HashSeq));
    part_held.push(sequence.temp_tag().await);
    let part = endpoint(2, &lookup).await;
    let part_router = part
        .router()
        .accept(blob::ALPN, BlobsProtocol::new(&part_store, None))
        .spawn();

    let mut host_nix = TempStore::new().await;
    let alone = closure::install(
        closure,
        None,
        &host,
        [part.id()],
        &mut host_nix.daemon,
        |_, _| {},
    )
    .await;
    assert!(matches!(alone, Err(Error::Unserved { .. })), "{alone:?}");
    let first = host_nix
        .daemon
        .query_path_info(&path_infos[0].store_path)
        .await
        .expect("the query after a provider failed");
    assert_eq!(first.as_ref(), Some(&path_infos[0]));

    let mut host_nix = TempStore::new().await;
    closure::install(
        closure,
        None,
        &host,
        [part.id(), whole.id()],
        &mut host_nix.daemon,
        |_, _| {},
    )
    .await
    .expect("the closure installed from the second provider");
    for path_info in &path_infos {
        let copied = host_nix
            .daemon
            .query_path_info(&path_info.store_path)
            .await
            .expect("the query");
        assert_eq!(copied.as_ref(), Some(path_info));
    }

    part_router.shutdown().await.expect("the router stops");
    whole_router.shutdown().await.expect("the router stops");
}

// A process's store in memory adds the closure of a path with no references and serves it; its
// observation of a store host stays pending until the store host, keeping what names the closure,
// fetches it; the store host installs it from its own blob store, and a host without one streams
// it from the store host. Given only its own endpoint as a provider, an installation dials
// nothing.
#[tokio::test(flavor = "multi_thread")]
async fn closure_moves_by_pull_from_memory() {
    let mut process_nix = TempStore::new().await;
    let path_info = file(&mut process_nix.daemon, "[cluster]\n").await;
    let store_path = path_info.store_path.clone();
    assert!(path_info.references.is_empty());

    let lookup = Loopback::default();
    let process = endpoint(1, &lookup).await;
    let process_store = Store::memory(&process);
    let (closure, held) = closure::add(&process_store, &store_path, &mut process_nix.daemon)
        .await
        .expect("the closure");
    let content = closure.content();
    let process_router = process
        .router()
        .accept(blob::ALPN, process_store.clone())
        .spawn();

    let (_object_dir, store_root) = directory();
    let store = endpoint(2, &lookup).await;
    let store_blobs = Store::open(&store_root, &store).await.expect("a store");
    let store_router = store
        .router()
        .accept(blob::ALPN, store_blobs.clone())
        .spawn();

    let observed = tokio::spawn({
        let process_store = process_store.clone();
        let host = store.id();
        async move { process_store.await_completion(content, host).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !observed.is_finished(),
        "observed before the store host fetched"
    );
    store_blobs
        .keep(&kept(closure, process.id()))
        .await
        .expect("the closure kept");
    store_blobs
        .fetch(content, [store.id(), process.id()])
        .await
        .expect("the closure fetched");
    tokio::time::timeout(Duration::from_secs(30), observed)
        .await
        .expect("observed in time")
        .expect("the observation runs")
        .expect("the store host holds the closure");
    drop(held);

    let mut object_nix = TempStore::new().await;
    closure::install(
        closure,
        Some(&store_blobs),
        &store,
        [process.id()],
        &mut object_nix.daemon,
        |_, _| {},
    )
    .await
    .expect("the closure installed from the store host's store");
    let copied = object_nix
        .daemon
        .query_path_info(&store_path)
        .await
        .expect("the query");
    assert_eq!(copied.as_ref(), Some(&path_info));

    let mut host_nix = TempStore::new().await;
    let host = endpoint(3, &lookup).await;
    closure::install(
        closure,
        None,
        &host,
        [host.id(), store.id()],
        &mut host_nix.daemon,
        |_, _| {},
    )
    .await
    .expect("the closure installed from the store host");
    let copied = host_nix
        .daemon
        .query_path_info(&store_path)
        .await
        .expect("the query");
    assert_eq!(copied.as_ref(), Some(&path_info));

    let installed = closure::install(
        closure,
        None,
        &host,
        [host.id()],
        &mut host_nix.daemon,
        |_, _| {},
    )
    .await;
    assert!(
        matches!(installed, Err(Error::NoProvider { .. })),
        "{installed:?}"
    );

    process_router.shutdown().await.expect("the router stops");
    store_router.shutdown().await.expect("the router stops");
}
