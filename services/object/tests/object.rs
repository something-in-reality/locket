//! The service test: two hosts' worth of the service. A blob on endpoint A,
//! its `PathInfo` published through a scratch broker, the fold and the cache
//! booted on endpoint B, and the bytes reaching B by pull alone.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use belmont_log::fixture::Broker;
use belmont_log::{At, Log};
use iroh::{Endpoint, RelayMode, SecretKey, endpoint::presets};
use iroh_blobs::Hash;
use mesh::Handlers;
use object::{Peers, Policy, Retention, Store};
use protocol::{Deploy, Event, PathInfo};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

// Returns a relayless endpoint on the loopback: the tests exercise the
// service, not reachability.
async fn endpoint() -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await
        .unwrap()
}

// Returns a handle on `broker`.
async fn open(broker: &Broker) -> Log {
    Log::open(broker.at()).await.unwrap()
}

// Returns a store's way to the log: a fresh connection per ask, exactly the
// production shape.
fn dial(broker: &Broker) -> object::Dial {
    let addr = broker.addr;
    object::dial(move || async move {
        Ok(Log::open(At::Local(addr.to_string(), Broker::account())).await?)
    })
}

// Returns the path info naming `blob` for `store_hash`.
fn path_info(store_hash: &str, blob: Hash, nar_size: u64) -> PathInfo {
    PathInfo {
        store_path: format!("/nix/store/{store_hash}-hello-1.0"),
        store_hash: store_hash.into(),
        nar_hash: "sha256-3HqjksZRNn6+KfY+8BAZXu3AmdR3Ndy+vlpYzw7wQi8=".into(),
        nar_size,
        references: vec![format!("{store_hash}-hello-1.0")],
        signatures: vec!["cluster:c2ln".into()],
        ca: None,
        blob: blob.as_bytes().to_vec(),
    }
}

// Returns a Deploy event placing `host` on the generation `store_path` names.
fn deploy(host: u8, store_path: &str) -> Event {
    Deploy {
        endpoint: SecretKey::from_bytes(&[host; 32])
            .public()
            .as_bytes()
            .to_vec(),
        rev: "r1".into(),
        digest: vec![host; 32],
        store_path: store_path.into(),
        apps: vec![],
        secrets: vec![],
        topology: None,
    }
    .into()
}

// Returns the answer to one HTTP/1.0 GET: connection-close framing, so the
// body is read-to-EOF and the test parses no chunking.
async fn get(addr: SocketAddr, path: &str) -> (u16, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(format!("GET {path} HTTP/1.0\r\nhost: cache\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let head_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("http response head");
    let head = String::from_utf8_lossy(&raw[..head_end]);
    let status = head
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .unwrap();
    (status, raw[head_end + 4..].to_vec())
}

// Blocks until `ready` holds, or fails the test.
async fn until(what: &str, mut ready: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready().await {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cache_serves_a_path_info_and_reads_the_nar_through_the_mesh() {
    let broker = Broker::start();

    // Host A holds the blob and serves it on the object ALPN, a handler in
    // the daemon's table, which is the only way this crate reaches a wire.
    let dir_a = tempfile::tempdir().unwrap();
    let store_a = Store::open(dir_a.path(), Policy::new(dial(&broker), Retention::Rooted))
        .await
        .unwrap();
    let nar: Vec<u8> = b"nar bytes, fake but faithful ".repeat(1000);
    let tag = store_a.blobs.add_bytes(nar.clone()).await.unwrap();
    let ep_a = endpoint().await;
    let host = ep_a.addr();
    let _router_a = Handlers::new()
        .route(object::ALPN, store_a.protocol())
        .serve(ep_a)
        .unwrap();

    // The path info travels the log, never naming a location.
    let log = open(&broker).await;
    let store_hash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let info = path_info(store_hash, tag.hash, nar.len() as u64);
    log.publish(&info).await.unwrap();

    // Host B: empty blob store, the fold, and the cache pointed at A.
    let dir_b = tempfile::tempdir().unwrap();
    let store_b = Store::open(dir_b.path(), Policy::new(dial(&broker), Retention::Rooted))
        .await
        .unwrap();
    let folding = store_b.clone();
    let follow = open(&broker).await;
    tokio::spawn(async move { folding.follow(&follow).await });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    // A peer nobody is listening on, ahead of the one that holds the blob:
    // the read-through tries the list in order, not its head alone.
    let dead = SecretKey::from_bytes(&[7u8; 32]).public().into();
    let peers = Peers::among([dead, host], SecretKey::from_bytes(&[9u8; 32]).public());
    assert!(!peers.hosting());
    let (_peers_tx, peers_rx) = tokio::sync::watch::channel(peers);
    let the_cache = object::cache::Cache::new(store_b.clone(), endpoint().await, peers_rx);
    tokio::spawn(object::cache::serve(listener, the_cache));

    let (status, body) = get(addr, "/nix-cache-info").await;
    assert_eq!(status, 200);
    assert_eq!(body, b"StoreDir: /nix/store\nPriority: 30\n");

    // The narinfo appears once the fold catches the path info up.
    until("narinfo never appeared", async || {
        get(addr, &format!("/{store_hash}.narinfo")).await.0 == 200
    })
    .await;
    let (_, body) = get(addr, &format!("/{store_hash}.narinfo")).await;
    assert_eq!(
        String::from_utf8(body).unwrap(),
        format!(
            "StorePath: /nix/store/{store_hash}-hello-1.0\n\
             URL: nar/{blob}.nar\n\
             Compression: none\n\
             NarHash: sha256-3HqjksZRNn6+KfY+8BAZXu3AmdR3Ndy+vlpYzw7wQi8=\n\
             NarSize: {size}\n\
             References: {store_hash}-hello-1.0\n\
             Sig: cluster:c2ln\n",
            blob = tag.hash,
            size = nar.len(),
        )
    );

    // B never held the blob: serving the nar is a mesh read-through from A,
    // byte-equal and cached locally.
    let (status, body) = get(addr, &format!("/nar/{}.nar", tag.hash)).await;
    assert_eq!(status, 200);
    assert_eq!(body, nar);
    assert!(store_b.blobs.blobs().has(tag.hash).await.unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn object_host_pulls_the_rooted_blob_and_the_mark_keeps_it() {
    let broker = Broker::start();

    // Host A holds the blob and serves it.
    let dir_a = tempfile::tempdir().unwrap();
    let store_a = Store::open(dir_a.path(), Policy::new(dial(&broker), Retention::Rooted))
        .await
        .unwrap();
    let nar: Vec<u8> = b"rooted bytes ".repeat(1000);
    let tag = store_a.blobs.add_bytes(nar.clone()).await.unwrap();
    let ep_a = endpoint().await;
    let host = ep_a.addr();
    let _router_a = Handlers::new()
        .route(object::ALPN, store_a.protocol())
        .serve(ep_a)
        .unwrap();

    // The log carries the path info and the Deploy that roots it.
    let log = open(&broker).await;
    let store_hash = "a".repeat(32);
    let path = format!("/nix/store/{store_hash}-hello-1.0");
    let info = path_info(&store_hash, tag.hash, nar.len() as u64);
    log.publish(&info).await.unwrap();
    log.publish(&deploy(2, &path)).await.unwrap();

    // Host B is the other object host: an empty store, the fold, then one
    // pull once the fold roots the blob.
    let dir_b = tempfile::tempdir().unwrap();
    let store_b = Store::open(
        dir_b.path(),
        Policy::new(dial(&broker), Retention::GraceDays(7)),
    )
    .await
    .unwrap();
    let folding = store_b.clone();
    let follow = open(&broker).await;
    tokio::spawn(async move { folding.follow(&follow).await });
    until("the fold never rooted the blob", async || {
        store_b.index.read().unwrap().rooted().contains(&store_hash)
    })
    .await;

    let ep_b = endpoint().await;
    let endpoint_b = ep_b.id();
    let peers = Peers::among([host, ep_b.addr()], endpoint_b);
    assert!(peers.hosting(), "B reads its role out of the host list");
    assert_eq!(peers.others().len(), 1, "and never asks itself");
    let (_peers_tx, peers) = tokio::sync::watch::channel(peers);

    assert_eq!(
        object::replicate::sync(&store_b, &ep_b, &peers)
            .await
            .unwrap(),
        1
    );
    assert!(store_b.blobs.blobs().has(tag.hash).await.unwrap());
    let root = store_b
        .blobs
        .tags()
        .get(object::root_tag(&tag.hash))
        .await
        .unwrap()
        .expect("the replica carries its root tag");
    assert_eq!(root.hash, tag.hash);
    // A second pass fetches nothing: the host converged.
    assert_eq!(
        object::replicate::sync(&store_b, &ep_b, &peers)
            .await
            .unwrap(),
        0
    );

    // The mark folds the same log and keeps the rooted blob.
    let keep = store_b.mark().await.unwrap();
    assert!(keep.contains(&tag.hash));
    // A blob no record names: the mark neither keeps nor tags it.
    let stray = store_b.blobs.add_bytes(b"stray".to_vec()).await.unwrap();
    let keep = store_b.mark().await.unwrap();
    assert!(!keep.contains(&stray.hash));
    assert!(
        store_b
            .blobs
            .tags()
            .get(stray.name.clone())
            .await
            .unwrap()
            .is_none(),
        "the mark reconciles stray tags away"
    );
    let hash = Hash::from(info.blob().unwrap());
    assert_eq!(keep.iter().collect::<Vec<_>>(), vec![&hash]);

    assert!(store_b.blobs.blobs().has(tag.hash).await.unwrap());
}

// The sweep may not begin before the mark reaches a fixpoint. A rooting Deploy
// whose closure the log does not describe leaves it short of one, so the mark
// refuses and the protect callback turns the refusal into
// `ProtectOutcome::Abort`. Deploys are keyed by endpoint and the newest roots,
// so publishing a newer Deploy for that host clears the condition on the next
// sweep: the operator verb the refusal names, and no new command.
#[tokio::test(flavor = "multi_thread")]
async fn a_deploy_the_log_cannot_describe_refuses_the_mark_until_a_newer_one_lands() {
    let broker = Broker::start();
    let log = open(&broker).await;

    // The mark replays the log itself, so the store needs no follow of its own.
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        dir.path(),
        Policy::new(dial(&broker), Retention::GraceDays(7)),
    )
    .await
    .unwrap();

    // A rooted closure the mark walks whole.
    let rooted = store
        .blobs
        .add_bytes(b"rooted bytes".to_vec())
        .await
        .unwrap();
    let store_hash = "a".repeat(32);
    let path = format!("/nix/store/{store_hash}-hello-1.0");
    log.publish(&path_info(&store_hash, rooted.hash, 12))
        .await
        .unwrap();
    log.publish(&deploy(2, &path)).await.unwrap();
    let keep = store.mark().await.expect("a mark at its fixpoint");
    assert_eq!(keep.iter().collect::<Vec<_>>(), vec![&rooted.hash]);

    // A Deploy naming a closure whose path info never arrives, and one naming a
    // record whose blob is no address and so never enters the fold, are the one
    // state: the log carries a rooting Deploy whose closure it does not
    // describe.
    let ghost = format!("/nix/store/{}-ghost", "z".repeat(32));
    log.publish(&deploy(3, &ghost)).await.unwrap();
    let malformed = "d".repeat(32);
    log.publish(&PathInfo {
        blob: b"not a blob address".to_vec(),
        references: vec![],
        ..path_info(&malformed, rooted.hash, 1)
    })
    .await
    .unwrap();
    log.publish(&deploy(4, &format!("/nix/store/{malformed}-hello-1.0")))
        .await
        .unwrap();
    let refusal = store
        .mark()
        .await
        .expect_err("the mark answered on a state the log does not describe")
        .to_string();
    for named in [
        ghost.as_str(),
        malformed.as_str(),
        "commit a revision to main",
    ] {
        assert!(refusal.contains(named), "{refusal}");
    }

    // A newer Deploy per host clears it. The superseded ones stay inside the
    // grace window, where a walk that cannot finish costs the window alone.
    for host in [3, 4] {
        log.publish(&deploy(host, &path)).await.unwrap();
    }
    let keep = store
        .mark()
        .await
        .expect("a newer Deploy clears the refusal");
    assert_eq!(keep.iter().collect::<Vec<_>>(), vec![&rooted.hash]);
}

// Publication is what obliges a replica and the deploy comes after. The builder
// publishes a closure's path info and waits for every replica before it
// publishes the Deploy that roots them, so a replica fetches a named blob while
// nothing roots it, and the probe watches it arrive over the same wire the
// builder's wait uses.
#[tokio::test(flavor = "multi_thread")]
async fn published_closure_replicates_before_its_deploy_and_the_probe_sees_it() {
    let broker = Broker::start();

    // Host A built the closure: the blob, its path info, and no Deploy at all.
    let dir_a = tempfile::tempdir().unwrap();
    let store_a = Store::open(
        dir_a.path(),
        Policy::new(dial(&broker), Retention::GraceDays(7)),
    )
    .await
    .unwrap();
    let nar: Vec<u8> = b"undeployed bytes ".repeat(1000);
    let tag = store_a.blobs.add_bytes(nar.clone()).await.unwrap();
    let ep_a = endpoint().await;
    let host_a = ep_a.addr();
    let _router_a = Handlers::new()
        .route(object::ALPN, store_a.protocol())
        .serve(ep_a.clone())
        .unwrap();

    let log = open(&broker).await;
    let store_hash = "b".repeat(32);
    log.publish(&path_info(&store_hash, tag.hash, nar.len() as u64))
        .await
        .unwrap();

    // Host B is the other object host: empty store, the fold, its own wire.
    let dir_b = tempfile::tempdir().unwrap();
    let store_b = Store::open(
        dir_b.path(),
        Policy::new(dial(&broker), Retention::GraceDays(7)),
    )
    .await
    .unwrap();
    let folding = store_b.clone();
    let follow = open(&broker).await;
    tokio::spawn(async move { folding.follow(&follow).await });
    let ep_b = endpoint().await;
    let host_b = ep_b.addr();
    let _router_b = Handlers::new()
        .route(object::ALPN, store_b.protocol())
        .serve(ep_b.clone())
        .unwrap();

    // The probe reads B's blob set off the wire: nothing there yet.
    assert_eq!(
        object::probe::absent(&store_a, &ep_a, &host_b, &[tag.hash])
            .await
            .unwrap(),
        1
    );

    // One malformed record must not take the pass with it: a record whose blob is
    // no address never enters the fold, and every blob that does have one is
    // still fetched. Folding it instead would leave a narinfo nothing can
    // complete, and propagating the refusal would mean no blob is ever
    // fetched again on this host.
    let malformed = "c".repeat(32);
    log.publish(&PathInfo {
        blob: b"not a blob address".to_vec(),
        ..path_info(&malformed, tag.hash, 1)
    })
    .await
    .unwrap();
    until("the path info never reached B's fold", async || {
        store_b.index.read().unwrap().blob(&store_hash).is_some()
    })
    .await;
    assert!(
        store_b.index.read().unwrap().blob(&malformed).is_none(),
        "a record naming no blob is dropped at the boundary"
    );

    // No Deploy roots the closure, and the replica fetches it anyway. The
    // grace window is what makes a published record live.
    let peers = Peers::among([host_a, host_b.clone()], ep_b.id());
    let (_peers_tx, peers) = tokio::sync::watch::channel(peers);
    assert_eq!(
        object::replicate::sync(&store_b, &ep_b, &peers)
            .await
            .unwrap(),
        1
    );
    assert!(store_b.blobs.blobs().has(tag.hash).await.unwrap());
    assert_eq!(
        object::probe::absent(&store_a, &ep_a, &host_b, &[tag.hash])
            .await
            .unwrap(),
        0
    );
    // A blob no record ever named reads as absent, never as a failure.
    let ghost = Hash::new(b"ghost");
    assert_eq!(
        object::probe::absent(&store_a, &ep_a, &host_b, &[tag.hash, ghost])
            .await
            .unwrap(),
        1
    );
}

// iroh calls the protect callback and reads its roots only afterwards, so a
// sweep whose replay finished before a build's path info was published sees a
// tag for a blob no record names. Those bytes exist nowhere else until the
// land, so the sweep must keep them. This drives the real GC loop: the protect
// callback, the mark, the tag reconcile and the sweep itself.
#[tokio::test(flavor = "multi_thread")]
async fn sweep_keeps_a_blob_ingest_tagged_before_its_path_info_arrived() {
    let broker = Broker::start();
    let log = open(&broker).await;

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        dir.path(),
        Policy {
            sweep: Duration::from_millis(200),
            ..Policy::new(dial(&broker), Retention::GraceDays(7))
        },
    )
    .await
    .unwrap();

    // A rooted closure, so the fold completes and the sweep is not aborted by
    // a held deploy.
    let rooted = store.blobs.add_bytes(b"rooted".to_vec()).await.unwrap();
    let store_hash = "a".repeat(32);
    let path = format!("/nix/store/{store_hash}-hello-1.0");
    log.publish(&path_info(&store_hash, rooted.hash, 6))
        .await
        .unwrap();
    log.publish(&deploy(2, &path)).await.unwrap();

    // A build in flight: ingest has tagged the blob and has not published its
    // path info yet.
    let ingested = store
        .blobs
        .add_bytes(b"just built".to_vec())
        .temp_tag()
        .await
        .unwrap();
    let fresh = ingested.hash();
    store
        .blobs
        .tags()
        .set(object::root_tag(&fresh), fresh)
        .await
        .unwrap();
    drop(ingested);

    // A blob nothing tags and no record names: the sweep's own evidence.
    let untagged = store
        .blobs
        .add_bytes(b"nobody wants this".to_vec())
        .temp_tag()
        .await
        .unwrap();
    let stray = untagged.hash();
    drop(untagged);

    let deadline = Instant::now() + Duration::from_secs(30);
    while store.blobs.blobs().has(stray).await.unwrap() {
        assert!(Instant::now() < deadline, "no sweep ever completed");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        store.blobs.blobs().has(fresh).await.unwrap(),
        "the sweep deleted a blob ingest had tagged and no host can fetch back"
    );
    assert!(store.blobs.blobs().has(rooted.hash).await.unwrap());
    // And the reconcile left ingest's tag alone rather than replacing it.
    assert_eq!(
        store
            .blobs
            .tags()
            .get(object::root_tag(&fresh))
            .await
            .unwrap()
            .expect("the fresh ingest keeps its tag")
            .hash,
        fresh
    );
}

// A toplevel whose record the fold refuses strands the closure below it: the
// walk cannot traverse a path info the fold never held, so the referenced path
// never enters the rooted set. Under `Retention::Rooted` no grace window stands
// behind it, and the sweep deletes bytes the running generation references.
#[tokio::test(flavor = "multi_thread")]
async fn sweep_keeps_the_closure_under_a_toplevel_whose_record_is_refused() {
    let broker = Broker::start();
    let log = open(&broker).await;

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        dir.path(),
        Policy {
            sweep: Duration::from_millis(200),
            ..Policy::new(dial(&broker), Retention::Rooted)
        },
    )
    .await
    .unwrap();

    // The referenced path: well formed, folded, its bytes here and rooted as
    // ingest and replication both leave them.
    let referenced = store
        .blobs
        .add_bytes(b"needed by the running generation".to_vec())
        .await
        .unwrap();
    let below = "b".repeat(32);
    log.publish(&PathInfo {
        references: vec![],
        ..path_info(&below, referenced.hash, 32)
    })
    .await
    .unwrap();
    store
        .blobs
        .tags()
        .set(object::root_tag(&referenced.hash), referenced.hash)
        .await
        .unwrap();

    // The toplevel the Deploy roots: its record names no blob address, so the
    // fold refuses it and the walk stops at it.
    let toplevel = "a".repeat(32);
    let path = format!("/nix/store/{toplevel}-hello-1.0");
    log.publish(&PathInfo {
        blob: b"not a blob address".to_vec(),
        references: vec![format!("{below}-hello-1.0")],
        ..path_info(&toplevel, referenced.hash, 6)
    })
    .await
    .unwrap();
    log.publish(&deploy(2, &path)).await.unwrap();

    // A blob nothing tags and no record names: the sweep's own evidence.
    let untagged = store
        .blobs
        .add_bytes(b"nobody wants this".to_vec())
        .temp_tag()
        .await
        .unwrap();
    let stray = untagged.hash();
    drop(untagged);

    // The mark is short of its fixpoint, so no sweep may begin: across many
    // sweep intervals nothing is deleted, the blob the running generation
    // references least of all.
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        assert!(
            store.blobs.blobs().has(referenced.hash).await.unwrap(),
            "the sweep deleted a blob the rooted generation references"
        );
        assert!(
            store.blobs.blobs().has(stray).await.unwrap(),
            "a sweep ran on a mark short of its fixpoint"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // And the refusal names the deploy, the store path under it the log does
    // not describe, and the move that clears it.
    let refusal = store.mark().await.expect_err("a partial mark").to_string();
    for named in [path.as_str(), "commit a revision to main"] {
        assert!(refusal.contains(named), "{refusal}");
    }
}
