//! Closures from one store to another, in process, each nix store served by `nix daemon --stdio`
//! in a temporary directory, and each host an iroh endpoint on loopback with relays disabled.
//!
//! A system's closure moves from a builder to an object host and installs on a host without a
//! blob store. The closure of a path with no references, as the declaration's directory is,
//! moves by pull from an operator's store in memory to a holder, which installs it from itself.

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

// The closure of a path holds it and the path it refers to; the object host keeps it, then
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
    let builder_store = Store::open(&builder_root, []).await.expect("a store");
    let held = builder_store
        .add(&store_path, &mut builder_daemon)
        .await
        .expect("the closure");
    let closure = Closure::from(held.hash());
    let closures = BTreeSet::from([closure]);
    builder_store
        .keep(&closures)
        .await
        .expect("the closure kept");
    drop(held);
    let builder = endpoint(1, &lookup).await;
    let builder_router = Router::builder(builder.clone())
        .accept(object::ALPN, builder_store.clone())
        .spawn();

    let (_object_dir, object_root) = directory();
    let object_store = Store::open(&object_root, []).await.expect("a store");
    let object = endpoint(2, &lookup).await;
    let object_router = Router::builder(object.clone())
        .accept(object::ALPN, object_store.clone())
        .spawn();
    object_store
        .keep(&closures)
        .await
        .expect("the closure kept");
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

// An operator's store in memory adds the closure of a path with no references and serves it; its
// observation of a holder stays pending until the holder, having tagged the closure, fetches it;
// the holder installs it from its own blob store, and a host without one streams it from the
// holder. Given only their own endpoint as a provider, fetch and install dial nothing.
#[tokio::test(flavor = "multi_thread")]
async fn closure_moves_by_pull_from_memory() {
    let (_operator_nix, operator_root) = directory();
    let store_path = evaluate(
        &operator_root,
        r#"builtins.toFile "cluster.toml" "[cluster]\n""#,
    )
    .await;
    let (mut operator_daemon, _operator_process) = daemon(&operator_root).await;
    let path_info = operator_daemon
        .query_path_info(&store_path)
        .await
        .expect("the query")
        .expect("the path");
    assert!(path_info.references.is_empty());

    let lookup = MemoryLookup::new();
    let operator_store = Store::memory();
    let held = operator_store
        .add(&store_path, &mut operator_daemon)
        .await
        .expect("the closure");
    let closure = Closure::from(held.hash());
    let operator = endpoint(1, &lookup).await;
    let operator_router = Router::builder(operator.clone())
        .accept(object::ALPN, operator_store.clone())
        .spawn();

    let (_holder_dir, holder_root) = directory();
    let holder_store = Store::open(&holder_root, []).await.expect("a store");
    let holder = endpoint(2, &lookup).await;
    let holder_router = Router::builder(holder.clone())
        .accept(object::ALPN, holder_store.clone())
        .spawn();

    let observed = tokio::spawn({
        let operator_store = operator_store.clone();
        let operator = operator.clone();
        let holder = holder.id();
        async move { operator_store.observe(closure, &operator, holder).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !observed.is_finished(),
        "observed before the holder fetched"
    );
    holder_store
        .keep(&BTreeSet::from([closure]))
        .await
        .expect("the closure kept");
    holder_store
        .fetch(closure, &holder, [holder.id(), operator.id()])
        .await
        .expect("the closure fetched");
    tokio::time::timeout(Duration::from_secs(30), observed)
        .await
        .expect("observed in time")
        .expect("the observation runs")
        .expect("the holder holds the closure");
    drop(held);

    let (_holder_nix, holder_nix_root) = directory();
    let (mut holder_daemon, _holder_process) = daemon(&holder_nix_root).await;
    holder_store
        .install(closure, &mut holder_daemon)
        .await
        .expect("the closure installed from the holder's store");
    let copied = holder_daemon
        .query_path_info(&store_path)
        .await
        .expect("the query");
    assert_eq!(copied.as_ref(), Some(&path_info));

    let (_host_nix, host_nix_root) = directory();
    let (mut host_daemon, _host_process) = daemon(&host_nix_root).await;
    let host = endpoint(3, &lookup).await;
    closure
        .install(&host, [host.id(), holder.id()], &mut host_daemon)
        .await
        .expect("the closure installed from the holder");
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

    operator_router.shutdown().await.expect("the router stops");
    holder_router.shutdown().await.expect("the router stops");
}
