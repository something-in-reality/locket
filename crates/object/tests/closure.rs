//! A closure from one store to another, in process: the builder adds the closure of a path that
//! refers to another from a store in a temporary directory, an object host fetches it from the
//! builder, and a host installs it from the object host into an empty store, each store served by
//! `nix daemon --stdio`, and each host an iroh endpoint on loopback with relays disabled.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Stdio;

use identity::SecretKey;
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, RelayMode};
use nix::{Daemon, System};
use object::Closure;
use object::server::Store;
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
fn directory() -> (TempDir, std::path::PathBuf) {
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

// The closure of a path holds it and the path it refers to; the object host fetches it from the
// builder; and the closure installs into an empty store with every path the builder's store
// records, the referred path first.
#[tokio::test(flavor = "multi_thread")]
async fn closure_installs_from_an_object_host() {
    let (_built, built) = directory();
    let printed = Command::new("nix")
        .args(["--extra-experimental-features", "nix-command flakes"])
        .args(["eval", "--raw", "--store"])
        .arg(&built)
        .args([
            "--expr",
            r#"builtins.toFile "referrer" "${builtins.toFile "referred" "hello"}""#,
        ])
        .output()
        .await
        .expect("nix runs");
    let system = System::from(
        String::from_utf8(printed.stdout)
            .expect("a path")
            .parse::<nix::StorePath>()
            .expect("a store path"),
    );
    let (mut builder_daemon, _builder_process) = daemon(&built).await;
    let path_infos = system
        .store_path()
        .closure(&mut builder_daemon)
        .await
        .expect("the closure");
    assert_eq!(path_infos.len(), 2);

    let lookup = MemoryLookup::new();
    let (_builder_dir, builder_root) = directory();
    let builder_store = Store::open(&builder_root).await.expect("a store");
    let held = builder_store
        .add(&system, &mut builder_daemon)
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
    let object_store = Store::open(&object_root).await.expect("a store");
    let object = endpoint(2, &lookup).await;
    let object_router = Router::builder(object.clone())
        .accept(object::ALPN, object_store.clone())
        .spawn();
    object_store
        .keep(&closures)
        .await
        .expect("the closure kept");
    object_store
        .fetch(closure, &object, [builder.id()])
        .await
        .expect("the closure fetched");

    let (_installed, installed) = directory();
    let (mut host_daemon, _host_process) = daemon(&installed).await;
    let host = endpoint(3, &lookup).await;
    closure
        .install(&host, object.id(), &mut host_daemon)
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
        .install(&host, object.id(), &mut host_daemon)
        .await
        .expect("an installed closure installs again");

    builder_router.shutdown().await.expect("the router stops");
    object_router.shutdown().await.expect("the router stops");
}
