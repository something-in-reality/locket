//! Closures from one store to another, in process, each nix store served by `nix daemon --stdio`
//! in a temporary directory, and each host an iroh endpoint on loopback with relays disabled.
//!
//! A system's closure moves from a builder to an object host and installs on a host without a
//! blob store. The closure of a path with no references, as a source is, moves by pull from an
//! process's store in memory to a object, which installs it from itself.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use identity::SecretKey;
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, RelayMode};
use nix::{Daemon, StorePath};
use object::server::Store;
use object::{Closure, Error};
use tempfile::TempDir;
use tokio::process::{Child, Command};

/// Returns a connection to `nix daemon --stdio` serving the store at `root`, and its process.
async fn daemon(root: &Path) -> (Daemon, Child) {
    let mut process = Command::new("nix")
        .args(["--extra-experimental-features", "nix-command"])
        .args(["daemon", "--stdio", "--store"])
        .arg(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("nix runs");
    let stream = tokio::io::join(
        process.stdout.take().expect("standard output is piped"),
        process.stdin.take().expect("standard input is piped"),
    );
    let daemon = Daemon::handshake(stream).await.expect("the handshake");
    (daemon, process)
}

/// Returns a new directory and its canonical path, the root a store takes.
fn directory() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("a directory");
    let root = dir.path().canonicalize().expect("the directory's path");
    (dir, root)
}

/// Returns the store path `expression` evaluates to, added to the store at `root`.
async fn evaluate(root: &Path, expression: &str) -> StorePath {
    let printed = Command::new("nix")
        .args(["--extra-experimental-features", "nix-command flakes"])
        .args(["eval", "--raw", "--store"])
        .arg(root)
        .args(["--expr", expression])
        .output()
        .await
        .expect("nix runs");
    String::from_utf8(printed.stdout)
        .expect("a path")
        .parse()
        .expect("a store path")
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
// builder's store records, the referred path first.
#[tokio::test(flavor = "multi_thread")]
async fn closure_installs_from_an_object_host() {
    let (_built, built) = directory();
    let store_path = evaluate(
        &built,
        r#"builtins.toFile "referrer" "${builtins.toFile "referred" "hello"}""#,
    )
    .await;
    let (mut builder_daemon, _builder_process) = daemon(&built).await;
    let path_infos = store_path
        .closure(&mut builder_daemon)
        .await
        .expect("the closure");
    assert_eq!(path_infos.len(), 2);

    let lookup = MemoryLookup::new();
    let (_builder_dir, builder_root) = directory();
    let builder_store = Store::open(&builder_root).await.expect("a store");
    let held = builder_store
        .add(&store_path, &mut builder_daemon)
        .await
        .expect("the closure");
    let closure = Closure::from(held.hash());
    let closures = BTreeSet::from([closure]);
    builder_store
        .tag(&closures)
        .await
        .expect("the closure tagged");
    drop(held);
    let builder = endpoint(1, &lookup).await;
    let builder_router = Router::builder(builder.clone())
        .accept(object::ALPN, builder_store.clone())
        .spawn();

    let (_object_dir, object_root) = directory();
    let object_store = Store::open(&object_root).await.expect("a store");
    let object = endpoint(2, &lookup).await;
    let object_router = Router::builder(object.clone())
        .accept(object::ALPN, object_store.clone())
        .spawn();
    object_store
        .tag(&closures)
        .await
        .expect("the closure tagged");
    object_store
        .fetch(closure, &object, [object.id(), builder.id()])
        .await
        .expect("the closure fetched");

    let (_installed, installed) = directory();
    let (mut host_daemon, _host_process) = daemon(&installed).await;
    let host = endpoint(3, &lookup).await;
    closure
        .install(&host, [object.id()], &mut host_daemon)
        .await
        .expect("the closure installed");
    for path_info in &path_infos {
        let copied = host_daemon
            .query_path_info(&path_info.store_path)
            .await
            .expect("the query");
        assert_eq!(copied.as_ref(), Some(path_info));
    }
    closure
        .install(&host, [object.id()], &mut host_daemon)
        .await
        .expect("an installed closure installs again");

    builder_router.shutdown().await.expect("the router stops");
    object_router.shutdown().await.expect("the router stops");
}

// An on-disk store whose files of a closure are gone still reports the closure whole; installing
// through it fails to read the blob, without waiting, and streams the path from a provider.
#[tokio::test(flavor = "multi_thread")]
async fn closure_installs_from_a_provider_when_the_store_fails_to_read_it() {
    let (_built, built) = directory();
    let large = "x".repeat(32 * 1024);
    let store_path = evaluate(&built, &format!(r#"builtins.toFile "large" "{large}""#)).await;
    let (mut builder_daemon, _builder_process) = daemon(&built).await;
    let path_info = builder_daemon
        .query_path_info(&store_path)
        .await
        .expect("the query")
        .expect("the path");

    let lookup = MemoryLookup::new();
    let builder_store = Store::memory();
    let held = builder_store
        .add(&store_path, &mut builder_daemon)
        .await
        .expect("the closure");
    let closure = Closure::from(held.hash());
    let builder = endpoint(1, &lookup).await;
    let builder_router = Router::builder(builder.clone())
        .accept(object::ALPN, builder_store.clone())
        .spawn();

    let (_object_dir, object_root) = directory();
    let object = endpoint(2, &lookup).await;
    let object_store = Store::open(&object_root).await.expect("a store");
    let closures = BTreeSet::from([closure]);
    object_store
        .tag(&closures)
        .await
        .expect("the closure tagged");
    object_store
        .fetch(closure, &object, [builder.id()])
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

    let object_store = Store::open(&object_root).await.expect("the store again");
    let (_installed, installed) = directory();
    let (mut object_daemon, _object_process) = daemon(&installed).await;
    let install = object_store.install(closure, &object, [builder.id()], &mut object_daemon);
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
// while the store is open, right after a fetch. The store opened on the copy says that it was
// not shut down, at a level a host's journal receives, reports no more of the closure than it
// holds, and after a fetch serves every blob of it.
#[tokio::test(flavor = "multi_thread")]
async fn store_that_was_not_shut_down_says_so_and_fetches_again() {
    use iroh_blobs::Hash;
    use iroh_blobs::get::request::get_blob;
    use tracing_subscriber::layer::SubscriberExt as _;

    let messages = Messages::default();
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(messages.clone()))
        .expect("the test's subscriber");

    let (_built, built) = directory();
    let large = "x".repeat(32 * 1024);
    let expression =
        format!(r#"builtins.toFile "referrer" "${{builtins.toFile "large" "{large}"}} {large}""#);
    let store_path = evaluate(&built, &expression).await;
    let (mut builder_daemon, _builder_process) = daemon(&built).await;
    let lookup = MemoryLookup::new();
    let builder_store = Store::memory();
    let held = builder_store
        .add(&store_path, &mut builder_daemon)
        .await
        .expect("the closure");
    let closure = Closure::from(held.hash());
    let builder = endpoint(1, &lookup).await;
    let builder_router = Router::builder(builder.clone())
        .accept(object::ALPN, builder_store.clone())
        .spawn();

    let (_object_dir, object_root) = directory();
    let object = endpoint(2, &lookup).await;
    let running = Store::open(object_root.join("running"))
        .await
        .expect("a store");
    let closures = BTreeSet::from([closure]);
    running.tag(&closures).await.expect("the closure tagged");
    running
        .fetch(closure, &object, [builder.id()])
        .await
        .expect("the closure fetched");
    copy(&object_root.join("running"), &object_root.join("killed"));

    let store = Store::open(object_root.join("killed"))
        .await
        .expect("the store again");
    let said = messages.0.lock().expect("the messages").clone();
    assert!(
        said.iter()
            .any(|message| message.contains("not shut down cleanly")),
        "{said:?}"
    );
    store
        .fetch(closure, &object, [builder.id()])
        .await
        .expect("the closure fetched again");
    let object_router = Router::builder(object.clone())
        .accept(object::ALPN, store)
        .spawn();
    let reader = endpoint(3, &lookup).await;
    let connection = reader
        .connect(object.id(), object::ALPN)
        .await
        .expect("a connection");
    let sequence = get_blob(connection.clone(), Hash::from(closure))
        .await
        .expect("the closure's hash sequence");
    assert_eq!(sequence.len(), 3 * 32);
    for hash in sequence.chunks(32) {
        let hash = Hash::from_bytes(hash.try_into().expect("a hash"));
        let blob = get_blob(connection.clone(), hash).await.expect("a blob");
        assert_eq!(Hash::new(&blob), hash);
    }

    object_router.shutdown().await.expect("the router stops");
    builder_router.shutdown().await.expect("the router stops");
}

// A provider that holds a closure's metadata and its first NAR alone fails part way: the paths it
// added stay, the next provider adds the rest over the same connection to the daemon, and the
// store holds every path.
#[tokio::test(flavor = "multi_thread")]
async fn closure_installs_from_the_next_provider_after_one_fails_part_way() {
    use iroh_blobs::api::blobs::AddBytesOptions;
    use iroh_blobs::get::request::get_blob;
    use iroh_blobs::store::mem::MemStore;
    use iroh_blobs::{BlobFormat, BlobsProtocol, Hash};

    let (_built, built) = directory();
    let store_path = evaluate(
        &built,
        r#"builtins.toFile "referrer" "${builtins.toFile "referred" "hello"}""#,
    )
    .await;
    let (mut builder_daemon, _builder_process) = daemon(&built).await;
    let path_infos = store_path
        .closure(&mut builder_daemon)
        .await
        .expect("the closure");

    let lookup = MemoryLookup::new();
    let whole_store = Store::memory();
    let held = whole_store
        .add(&store_path, &mut builder_daemon)
        .await
        .expect("the closure");
    let closure = Closure::from(held.hash());
    let whole = endpoint(1, &lookup).await;
    let whole_router = Router::builder(whole.clone())
        .accept(object::ALPN, whole_store.clone())
        .spawn();

    let host = endpoint(3, &lookup).await;
    let connection = host
        .connect(whole.id(), object::ALPN)
        .await
        .expect("a connection");
    let blob = async |hash: Hash| get_blob(connection.clone(), hash).await.expect("a blob");
    let sequence = blob(Hash::from(closure)).await;
    let part_store = MemStore::new();
    let mut part_held = Vec::new();
    for hash in sequence.chunks(32).take(2) {
        let hash = Hash::from_bytes(hash.try_into().expect("a hash"));
        part_held.push(part_store.add_bytes(blob(hash).await).temp_tag().await);
    }
    let options = AddBytesOptions {
        data: sequence,
        format: BlobFormat::HashSeq,
    };
    part_held.push(part_store.add_bytes_with_opts(options).temp_tag().await);
    let part = endpoint(2, &lookup).await;
    let part_router = Router::builder(part.clone())
        .accept(object::ALPN, BlobsProtocol::new(&part_store, None))
        .spawn();

    let (_installed, installed) = directory();
    let (mut host_daemon, _host_process) = daemon(&installed).await;
    let alone = closure.install(&host, [part.id()], &mut host_daemon).await;
    assert!(matches!(alone, Err(Error::Nix(_))), "{alone:?}");
    let first = host_daemon
        .query_path_info(&path_infos[0].store_path)
        .await
        .expect("the query after a provider failed");
    assert_eq!(first.as_ref(), Some(&path_infos[0]));

    let (_installed, installed) = directory();
    let (mut host_daemon, _host_process) = daemon(&installed).await;
    closure
        .install(&host, [part.id(), whole.id()], &mut host_daemon)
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

// An process's store in memory adds the closure of a path with no references and serves it; its
// observation of a object stays pending until the object, having tagged the closure, fetches it;
// the object installs it from its own blob store, and a host without one streams it from the
// object. Given only their own endpoint as a provider, fetch and install dial nothing.
#[tokio::test(flavor = "multi_thread")]
async fn closure_moves_by_pull_from_memory() {
    let (_process_nix, process_root) = directory();
    let store_path = evaluate(
        &process_root,
        r#"builtins.toFile "cluster.toml" "[cluster]\n""#,
    )
    .await;
    let (mut process_daemon, _process_process) = daemon(&process_root).await;
    let path_info = process_daemon
        .query_path_info(&store_path)
        .await
        .expect("the query")
        .expect("the path");
    assert!(path_info.references.is_empty());

    let lookup = MemoryLookup::new();
    let process_store = Store::memory();
    let held = process_store
        .add(&store_path, &mut process_daemon)
        .await
        .expect("the closure");
    let closure = Closure::from(held.hash());
    let process = endpoint(1, &lookup).await;
    let process_router = Router::builder(process.clone())
        .accept(object::ALPN, process_store.clone())
        .spawn();

    let (_object_dir, object_root) = directory();
    let object_store = Store::open(&object_root).await.expect("a store");
    let object = endpoint(2, &lookup).await;
    let object_router = Router::builder(object.clone())
        .accept(object::ALPN, object_store.clone())
        .spawn();

    let observed = tokio::spawn({
        let process_store = process_store.clone();
        let process = process.clone();
        let object = object.id();
        async move { process_store.observe(closure, &process, object).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !observed.is_finished(),
        "observed before the object host fetched"
    );
    object_store
        .tag(&BTreeSet::from([closure]))
        .await
        .expect("the closure tagged");
    object_store
        .fetch(closure, &object, [object.id(), process.id()])
        .await
        .expect("the closure fetched");
    tokio::time::timeout(Duration::from_secs(30), observed)
        .await
        .expect("observed in time")
        .expect("the observation runs")
        .expect("the object host holds the closure");
    drop(held);

    let (_object_nix, object_nix_root) = directory();
    let (mut object_daemon, _object_process) = daemon(&object_nix_root).await;
    object_store
        .install(closure, &object, [process.id()], &mut object_daemon)
        .await
        .expect("the closure installed from the object host's store");
    let copied = object_daemon
        .query_path_info(&store_path)
        .await
        .expect("the query");
    assert_eq!(copied.as_ref(), Some(&path_info));

    let (_host_nix, host_nix_root) = directory();
    let (mut host_daemon, _host_process) = daemon(&host_nix_root).await;
    let host = endpoint(3, &lookup).await;
    closure
        .install(&host, [host.id(), object.id()], &mut host_daemon)
        .await
        .expect("the closure installed from the object host");
    let copied = host_daemon
        .query_path_info(&store_path)
        .await
        .expect("the query");
    assert_eq!(copied.as_ref(), Some(&path_info));

    let installed = closure.install(&host, [host.id()], &mut host_daemon).await;
    assert!(
        matches!(installed, Err(Error::NoProvider { .. })),
        "{installed:?}"
    );
    let fetched = Store::memory().fetch(closure, &host, [host.id()]).await;
    assert!(
        matches!(fetched, Err(Error::NoProvider { .. })),
        "{fetched:?}"
    );

    process_router.shutdown().await.expect("the router stops");
    object_router.shutdown().await.expect("the router stops");
}
