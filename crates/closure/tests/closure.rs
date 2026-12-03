//! Closures from one store to another, in process, each nix store served by `nix daemon --stdio`
//! in a temporary directory, and each host an iroh endpoint on loopback with relays disabled.
//!
//! A system's closure moves from a builder to an object host and installs on a host without a
//! blob store. The closure of a path with no references, as a source is, moves by pull from a
//! process's store in memory to an object host, which installs it from itself.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use closure::Error;
use identity::SecretKey;
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, RelayMode};
use nix::{Daemon, FileSystemObject, PathInfo, StorePath, Tree};
use object::{Prefix, Store};
use tempfile::TempDir;
use tokio::io::AsyncReadExt as _;

/// The prefix the tests' stores tag closures under.
const TAG: Prefix = Prefix::from_static("closure");

/// Returns a connection to a daemon serving the store at `root`.
async fn daemon(root: &Path) -> Daemon {
    Daemon::spawn(root).await.expect("the daemon")
}

/// Returns a new directory and its canonical path, the root a store takes.
fn directory() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("a directory");
    let root = dir.path().canonicalize().expect("the directory's path");
    (dir, root)
}

/// Adds a file holding `contents` to the store `daemon` holds, and returns what the store
/// records of it: a path with no references.
async fn file(daemon: &mut Daemon, contents: &str) -> PathInfo {
    let file = FileSystemObject::Regular {
        executable: false,
        contents: contents.as_bytes().to_vec(),
    };
    let tree = Tree::add(daemon, &file).await.expect("the file");
    let queried = daemon.query_path_info(tree.store_path()).await;
    queried.expect("the query").expect("the path")
}

/// Adds a file to the store `daemon` holds, and a path of other contents that refers to it, and
/// returns the referring path.
async fn referrer(daemon: &mut Daemon) -> StorePath {
    let referred = file(daemon, "hello").await;
    let contents = file(daemon, "refers to hello").await;
    let mut nar = Vec::new();
    let (mut reader, sink) = tokio::io::simplex(1024);
    let (sent, read) = tokio::join!(
        daemon.nar_from_path(&contents, sink),
        reader.read_to_end(&mut nar)
    );
    sent.expect("the NAR");
    read.expect("the NAR read");
    let referrer = PathInfo {
        store_path: "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-referrer"
            .parse()
            .expect("a store path"),
        references: BTreeSet::from([referred.store_path]),
        ca: None,
        ..contents
    };
    let added = daemon.add_to_store_nar(&referrer, nar.as_slice()).await;
    added.expect("the referrer");
    referrer.store_path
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

// The closure of a path holds it and the path it refers to; the object host tags it, then
// fetches it from the builder; and the closure installs into an empty store with every path the
// builder's store records, the referred path first, its progress rising from none of the closure's
// NAR size to all of it.
#[tokio::test(flavor = "multi_thread")]
async fn closure_installs_from_an_object_host() {
    let (_built, built) = directory();
    let mut builder_daemon = daemon(&built).await;
    let store_path = referrer(&mut builder_daemon).await;
    let path_infos = store_path
        .closure(&mut builder_daemon)
        .await
        .expect("the closure");
    assert_eq!(path_infos.len(), 2);

    let lookup = MemoryLookup::new();
    let (_builder_dir, builder_root) = directory();
    let builder = endpoint(1, &lookup).await;
    let builder_store = Store::open(&builder_root, &builder, None)
        .await
        .expect("a store");
    let (closure, held) = closure::add(&builder_store, &store_path, &mut builder_daemon)
        .await
        .expect("the closure");
    let content = closure::content(closure);
    builder_store
        .tag(&TAG, [content])
        .await
        .expect("the closure tagged");
    drop(held);
    let builder_router = Router::builder(builder.clone())
        .accept(object::ALPN, builder_store.clone())
        .spawn();

    let (_object_dir, object_root) = directory();
    let object = endpoint(2, &lookup).await;
    let object_store = Store::open(&object_root, &object, None)
        .await
        .expect("a store");
    let object_router = Router::builder(object.clone())
        .accept(object::ALPN, object_store.clone())
        .spawn();
    object_store
        .tag(&TAG, [content])
        .await
        .expect("the closure tagged");
    object_store
        .fetch(content, [object.id(), builder.id()])
        .await
        .expect("the closure fetched");

    let (_installed, installed) = directory();
    let mut host_daemon = daemon(&installed).await;
    let host = endpoint(3, &lookup).await;
    let mut reported = Vec::new();
    let progress = |held, total| reported.push((held, total));
    closure::install(
        closure,
        None,
        &host,
        [object.id()],
        &mut host_daemon,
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
        let copied = host_daemon
            .query_path_info(&path_info.store_path)
            .await
            .expect("the query");
        assert_eq!(copied.as_ref(), Some(path_info));
    }
    closure::install(
        closure,
        None,
        &host,
        [object.id()],
        &mut host_daemon,
        |_, _| {},
    )
    .await
    .expect("an installed closure installs again");

    builder_router.shutdown().await.expect("the router stops");
    object_router.shutdown().await.expect("the router stops");
}

// A source installed from a closure keeps the content address its store records, and a path
// without one keeps none, so the installing store copies each on as nix copies a source.
#[tokio::test(flavor = "multi_thread")]
async fn installed_paths_keep_their_content_address() {
    let (_built, built) = directory();
    let mut builder_daemon = daemon(&built).await;
    let store_path = referrer(&mut builder_daemon).await;
    let path_infos = store_path
        .closure(&mut builder_daemon)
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

    let lookup = MemoryLookup::new();
    let builder = endpoint(1, &lookup).await;
    let builder_store = Store::memory(&builder);
    let (closure, _held) = closure::add(&builder_store, &store_path, &mut builder_daemon)
        .await
        .expect("the closure");
    let builder_router = Router::builder(builder.clone())
        .accept(object::ALPN, builder_store.clone())
        .spawn();

    let (_installed, installed) = directory();
    let mut host_daemon = daemon(&installed).await;
    let host = endpoint(2, &lookup).await;
    closure::install(
        closure,
        None,
        &host,
        [builder.id()],
        &mut host_daemon,
        |_, _| {},
    )
    .await
    .expect("the closure installed");
    let mut copied = Vec::new();
    for path_info in &path_infos {
        let queried = host_daemon.query_path_info(&path_info.store_path).await;
        copied.push(queried.expect("the query").expect("the path"));
    }
    assert_eq!(copied, path_infos);

    builder_router.shutdown().await.expect("the router stops");
}

// An on-disk store whose files of a closure are gone still reports the closure whole; installing
// through it fails to read the blob, without waiting, and streams the path from a provider.
#[tokio::test(flavor = "multi_thread")]
async fn closure_installs_from_a_provider_when_the_store_fails_to_read_it() {
    let (_built, built) = directory();
    let mut builder_daemon = daemon(&built).await;
    let path_info = file(&mut builder_daemon, &"x".repeat(32 * 1024)).await;
    let store_path = path_info.store_path.clone();

    let lookup = MemoryLookup::new();
    let builder = endpoint(1, &lookup).await;
    let builder_store = Store::memory(&builder);
    let (closure, _held) = closure::add(&builder_store, &store_path, &mut builder_daemon)
        .await
        .expect("the closure");
    let content = closure::content(closure);
    let builder_router = Router::builder(builder.clone())
        .accept(object::ALPN, builder_store.clone())
        .spawn();

    let (_object_dir, object_root) = directory();
    let object = endpoint(2, &lookup).await;
    let object_store = Store::open(&object_root, &object, None)
        .await
        .expect("a store");
    object_store
        .tag(&TAG, [content])
        .await
        .expect("the closure tagged");
    object_store
        .fetch(content, [builder.id()])
        .await
        .expect("the closure fetched");
    iroh::protocol::ProtocolHandler::shutdown(&object_store).await;
    drop(object_store);
    let mut removed = 0;
    let mut directories = vec![object_root.clone()];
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

    let object_store = Store::open(&object_root, &object, None)
        .await
        .expect("the store again");
    let (_installed, installed) = directory();
    let mut object_daemon = daemon(&installed).await;
    let install = closure::install(
        closure,
        Some(&object_store),
        &object,
        [builder.id()],
        &mut object_daemon,
        |_, _| {},
    );
    tokio::time::timeout(Duration::from_secs(60), install)
        .await
        .expect("the installation ends")
        .expect("the closure installed from the provider");
    let copied = object_daemon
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

    let (_built, built) = directory();
    let mut builder_daemon = daemon(&built).await;
    let store_path = referrer(&mut builder_daemon).await;
    let path_infos = store_path
        .closure(&mut builder_daemon)
        .await
        .expect("the closure");

    let lookup = MemoryLookup::new();
    let whole = endpoint(1, &lookup).await;
    let whole_store = Store::memory(&whole);
    let (closure, _held) = closure::add(&whole_store, &store_path, &mut builder_daemon)
        .await
        .expect("the closure");
    let content = closure::content(closure);
    let whole_router = Router::builder(whole.clone())
        .accept(object::ALPN, whole_store.clone())
        .spawn();

    let host = endpoint(3, &lookup).await;
    let connection = host
        .connect(whole.id(), object::ALPN)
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
    let part_router = Router::builder(part.clone())
        .accept(object::ALPN, BlobsProtocol::new(&part_store, None))
        .spawn();

    let (_installed, installed) = directory();
    let mut host_daemon = daemon(&installed).await;
    let alone = closure::install(
        closure,
        None,
        &host,
        [part.id()],
        &mut host_daemon,
        |_, _| {},
    )
    .await;
    assert!(matches!(alone, Err(Error::Unserved { .. })), "{alone:?}");
    let first = host_daemon
        .query_path_info(&path_infos[0].store_path)
        .await
        .expect("the query after a provider failed");
    assert_eq!(first.as_ref(), Some(&path_infos[0]));

    let (_installed, installed) = directory();
    let mut host_daemon = daemon(&installed).await;
    closure::install(
        closure,
        None,
        &host,
        [part.id(), whole.id()],
        &mut host_daemon,
        |_, _| {},
    )
    .await
    .expect("the closure installed from the second provider");
    for path_info in &path_infos {
        let copied = host_daemon
            .query_path_info(&path_info.store_path)
            .await
            .expect("the query");
        assert_eq!(copied.as_ref(), Some(path_info));
    }

    part_router.shutdown().await.expect("the router stops");
    whole_router.shutdown().await.expect("the router stops");
}

// A process's store in memory adds the closure of a path with no references and serves it; its
// observation of an object host stays pending until the object host, having tagged the closure,
// fetches it; the object host installs it from its own blob store, and a host without one streams
// it from the object host. Given only its own endpoint as a provider, an installation dials
// nothing.
#[tokio::test(flavor = "multi_thread")]
async fn closure_moves_by_pull_from_memory() {
    let (_process_nix, process_root) = directory();
    let mut process_daemon = daemon(&process_root).await;
    let path_info = file(&mut process_daemon, "[cluster]\n").await;
    let store_path = path_info.store_path.clone();
    assert!(path_info.references.is_empty());

    let lookup = MemoryLookup::new();
    let process = endpoint(1, &lookup).await;
    let process_store = Store::memory(&process);
    let (closure, held) = closure::add(&process_store, &store_path, &mut process_daemon)
        .await
        .expect("the closure");
    let content = closure::content(closure);
    let process_router = Router::builder(process.clone())
        .accept(object::ALPN, process_store.clone())
        .spawn();

    let (_object_dir, object_root) = directory();
    let object = endpoint(2, &lookup).await;
    let object_store = Store::open(&object_root, &object, None)
        .await
        .expect("a store");
    let object_router = Router::builder(object.clone())
        .accept(object::ALPN, object_store.clone())
        .spawn();

    let observed = tokio::spawn({
        let process_store = process_store.clone();
        let object = object.id();
        async move { process_store.await_completion(content, object).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !observed.is_finished(),
        "observed before the object host fetched"
    );
    object_store
        .tag(&TAG, [content])
        .await
        .expect("the closure tagged");
    object_store
        .fetch(content, [object.id(), process.id()])
        .await
        .expect("the closure fetched");
    tokio::time::timeout(Duration::from_secs(30), observed)
        .await
        .expect("observed in time")
        .expect("the observation runs")
        .expect("the object host holds the closure");
    drop(held);

    let (_object_nix, object_nix_root) = directory();
    let mut object_daemon = daemon(&object_nix_root).await;
    closure::install(
        closure,
        Some(&object_store),
        &object,
        [process.id()],
        &mut object_daemon,
        |_, _| {},
    )
    .await
    .expect("the closure installed from the object host's store");
    let copied = object_daemon
        .query_path_info(&store_path)
        .await
        .expect("the query");
    assert_eq!(copied.as_ref(), Some(&path_info));

    let (_host_nix, host_nix_root) = directory();
    let mut host_daemon = daemon(&host_nix_root).await;
    let host = endpoint(3, &lookup).await;
    closure::install(
        closure,
        None,
        &host,
        [host.id(), object.id()],
        &mut host_daemon,
        |_, _| {},
    )
    .await
    .expect("the closure installed from the object host");
    let copied = host_daemon
        .query_path_info(&store_path)
        .await
        .expect("the query");
    assert_eq!(copied.as_ref(), Some(&path_info));

    let installed = closure::install(
        closure,
        None,
        &host,
        [host.id()],
        &mut host_daemon,
        |_, _| {},
    )
    .await;
    assert!(
        matches!(installed, Err(Error::NoProvider { .. })),
        "{installed:?}"
    );

    process_router.shutdown().await.expect("the router stops");
    object_router.shutdown().await.expect("the router stops");
}
