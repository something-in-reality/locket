//! The service test: two hosts' worth of the service. A closure ingested on
//! endpoint A, its records published through a scratch broker, the fold and the
//! cache booted on endpoint B, and the bytes reaching B by pull alone — one
//! connection for the whole closure.
//!
//! Inside the crate, so what a test reaches for is what the crate keeps
//! private: the public surface is the daemon's and the builder's, and no
//! wider.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use belmont_log::fixture::Broker;
use belmont_log::{At, Log};
use futures_util::future::BoxFuture;
use iroh::address_lookup::MemoryLookup;
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{Endpoint, EndpointAddr, RelayMode, SecretKey, endpoint::presets};
use iroh_blobs::protocol::{GetRequest, PushRequest};
use iroh_blobs::{BlobsProtocol, Hash};
use protocol::{Deploy, Event, PathInfo, Rev, StorePath, Topology};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::peers::Watch;
use crate::{Closure, Policy, Retention, Store, cache, gc, index, replicate};

// The ALPN is iroh-blobs' own and this is where it is pinned. An iroh-blobs
// bump that moves it would make hosts mid-rollout mutually unreachable on the
// object wire, and the symptom "object hosts still lack N blobs" names
// durability rather than the protocol.
#[test]
fn object_wire_is_the_alpn_iroh_blobs_publishes() {
    assert_eq!(crate::ALPN, b"/iroh-bytes/4");
}

// Returns a relayless endpoint on the loopback, resolving whatever addresses
// it is told: the tests exercise the service, not reachability, and the
// downloader dials an endpoint id exactly as production does.
async fn endpoint() -> (Endpoint, MemoryLookup) {
    let lookup = MemoryLookup::new();
    let endpoint = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .address_lookup(lookup.clone())
        .bind_addr((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .bind()
        .await
        .unwrap();
    (endpoint, lookup)
}

// Returns the address `endpoint` is reachable at on loopback.
fn addr(endpoint: &Endpoint) -> EndpointAddr {
    EndpointAddr::new(endpoint.id()).with_ip_addr(endpoint.bound_sockets()[0])
}

// Counts the connections a host accepts on the object wire, then serves them:
// what is under test is how many, not what they carry.
#[derive(Debug)]
struct Counted {
    inner: BlobsProtocol,
    accepted: Arc<AtomicUsize>,
}

impl ProtocolHandler for Counted {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        self.accepted.fetch_add(1, Ordering::SeqCst);
        self.inner.accept(connection).await
    }
}

// Returns a handle on `broker`.
async fn open(broker: &Broker) -> Log {
    Log::open(broker.at()).await.unwrap()
}

// A store's way to the log: a fresh connection per ask, exactly the
// production shape.
#[derive(Debug)]
struct Scratch(SocketAddr);

impl belmont_log::Dial for Scratch {
    fn dial(&self) -> BoxFuture<'_, Result<Log, Box<dyn std::error::Error + Send + Sync>>> {
        let addr = self.0;
        Box::pin(
            async move { Ok(Log::open(At::Local(addr.to_string(), Broker::account())).await?) },
        )
    }
}

// Returns a store's way to `broker`.
fn dial(broker: &Broker) -> Arc<dyn belmont_log::Dial> {
    Arc::new(Scratch(broker.addr))
}

// Returns the object hosts `object` names, watched, read against `endpoint`.
//
// The sender is dropped: a watch still borrows the last value sent, and
// nothing here moves the topology after the boot.
fn hosts(object: Vec<identity::EndpointId>, endpoint: identity::EndpointId) -> Watch {
    let (_, watching) = tokio::sync::watch::channel(Some(Topology {
        log: Vec::new(),
        object,
        member: Vec::new(),
    }));
    Watch::new(watching, endpoint)
}

// Marks against `broker` under `retention`, as the sweep's protect callback
// does: a connection of its own, a replay of its own, and the liveness
// derived from it.
async fn mark(
    broker: &Broker,
    retention: Retention,
) -> crate::Result<std::collections::HashSet<Hash>> {
    gc::mark(&open(broker).await, retention.window()).await
}

// A run that died part way is not a value: the ingest answers with the run's
// own refusal, nothing stands under the address the whole run would have had,
// and no tag stands over the bytes that did arrive, so the sweep collects
// them. Every byte this store holds enters through the one verb, so this is
// the property a closure's nars and a build's transcript both rest on, and it
// is the dependency's behaviour, so it is pinned here rather than assumed.
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_that_ends_on_a_refusal_is_refused_and_leaves_no_tag() {
    let dir = tempfile::tempdir().unwrap();
    // The sweep never fires inside this test, so the way to the log is never
    // dialed.
    let dial = Arc::new(Scratch(SocketAddr::from((Ipv4Addr::LOCALHOST, 1))));
    let store = Store::open(dir.path(), Policy::new(dial, Retention::Rooted))
        .await
        .unwrap();
    let (arrived, rest) = (b"partial".as_slice(), b" and the rest".as_slice());

    let torn = store
        .add_stream(futures_util::stream::iter([
            Ok(bytes::Bytes::from_static(b"partial")),
            Err(std::io::Error::other("the tool objects")),
        ]))
        .await;

    let refusal = torn
        .expect_err("a torn stream answered with a blob")
        .to_string();
    assert!(refusal.contains("the tool objects"), "{refusal}");
    let whole: Vec<u8> = [arrived, rest].concat();
    assert!(!store.blobs.blobs().has(Hash::new(&whole)).await.unwrap());
    assert_eq!(
        futures_util::StreamExt::count(store.blobs.tags().list().await.unwrap()).await,
        0
    );
}

// The store's metadata is committed in batches: the meta actor accumulates
// commands into one redb transaction and commits when the batch fills or its
// timer fires, so a process that exits inside that window leaves bytes on disk
// that the reopened index no longer names: blobs the log says this host holds
// and it can no longer serve. Two runtimes, because the exit under test is a
// daemon's: the first store's actor is dropped with the runtime it ran on, with
// no window for a timer to save what the shutdown is there to commit.
#[test]
fn a_store_shut_down_comes_back_holding_what_it_took() {
    // How long the reopened store gets: enough for a cold open, short enough
    // that a store that never let go of its database is a failing test.
    const REOPEN: Duration = Duration::from_secs(10);

    let dir = tempfile::tempdir().unwrap();
    // The sweep never fires inside this test, so the way to the log is never
    // dialed.
    let dial = || Arc::new(Scratch(SocketAddr::from((Ipv4Addr::LOCALHOST, 1))));
    let words = bytes::Bytes::from_static(b"the bytes an ingest took");

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let taken = runtime.block_on(async {
        let store = Store::open(dir.path(), Policy::new(dial(), Retention::Rooted))
            .await
            .unwrap();
        let blob = store
            .add_stream(futures_util::stream::iter([Ok(words)]))
            .await
            .unwrap();
        store.shutdown().await.unwrap();
        blob.hash
    });
    // A store with a collection interval never terminates by dropping, so the
    // runtime is put down on a bound rather than waited on: what the assert
    // below then reads is what the shutdown committed.
    runtime.shutdown_timeout(Duration::from_secs(5));

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let held = runtime.block_on(async {
        // Bounded, because the other half of a shutdown is the database
        // released: a store still holding it is a reopen that never returns.
        let store = tokio::time::timeout(
            REOPEN,
            Store::open(dir.path(), Policy::new(dial(), Retention::Rooted)),
        )
        .await
        .expect("the shut-down store released its database")
        .unwrap();
        let held = store.blobs.blobs().has(taken).await.unwrap();
        store.shutdown().await.unwrap();
        held
    });
    assert!(held, "the store came back without the blob it took");
}

// Returns the store path the store hash `store_hash` names.
fn path(store_hash: &str) -> StorePath {
    format!("/nix/store/{store_hash}-hello-1.0")
        .parse()
        .expect("a store path")
}

// Returns the revision every fixture record names.
fn rev() -> Rev {
    "e4bae1bd10c9c57b2cf517953ab70060a828ee6f"
        .parse()
        .expect("a revision")
}

// Returns the path info naming `blob` for `store_hash`.
fn path_info(store_hash: &str, blob: Hash, nar_size: u64) -> PathInfo {
    PathInfo {
        store_path: path(store_hash),
        nar_hash: "sha256-3HqjksZRNn6+KfY+8BAZXu3AmdR3Ndy+vlpYzw7wQi8=".into(),
        nar_size,
        references: vec![path(store_hash)],
        signatures: vec!["cluster:c2ln".into()],
        ca: None,
        blob: protocol::Hash::from(*blob.as_bytes()),
    }
}

// Returns a Deploy event placing `host` on the generation `store_path` names,
// carried by the hash sequence `closure`.
fn deploy(host: u8, store_path: &StorePath, closure: Hash) -> Event {
    Deploy {
        endpoint: SecretKey::from_bytes(&[host; 32]).public(),
        rev: rev(),
        digest: protocol::Hash::from([host; 32]),
        store_path: store_path.clone(),
        apps: vec![],
        topology: None,
        closure: protocol::Hash::from(*closure.as_bytes()),
    }
    .into()
}

// Returns the members a closure is made of: one store hash per nixbase32
// character given, and a nar to match.
fn members(names: &[&str]) -> Vec<(String, Vec<u8>)> {
    names
        .iter()
        .map(|c| {
            (
                c.repeat(32),
                format!("nar for {c} ").repeat(500).into_bytes(),
            )
        })
        .collect()
}

// Ingests one closure into `store`: `members` nars, one path info each, and the
// hash sequence naming them all. The toplevel is the first member, which
// references the rest, so the log describes the whole closure.
async fn ingest(store: &Store, members: &[(String, Vec<u8>)]) -> Closure {
    let mut pins = Vec::new();
    let mut path_infos = Vec::new();
    for (store_hash, nar) in members {
        let pin = store
            .blobs
            .add_bytes(nar.clone())
            .temp_tag()
            .await
            .expect("the nar");
        path_infos.push(PathInfo {
            references: members.iter().map(|(hash, _)| path(hash)).collect(),
            ..path_info(store_hash, pin.hash(), nar.len() as u64)
        });
        pins.push(pin);
    }
    Closure::new(store, path_infos).await.expect("the closure")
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
    let (ep_a, _lookup_a) = endpoint().await;
    let host = addr(&ep_a);
    let _router_a = Router::builder(ep_a)
        .accept(crate::ALPN, store_a.protocol())
        .spawn();

    // The path info travels the log, never naming a location.
    let log = open(&broker).await;
    let store_hash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let info = path_info(store_hash, tag.hash, nar.len() as u64);
    log.publish_all([&info]).await.unwrap();

    // Host B: empty blob store, the fold, and the cache pointed at A.
    let dir_b = tempfile::tempdir().unwrap();
    let store_b = Store::open(dir_b.path(), Policy::new(dial(&broker), Retention::Rooted))
        .await
        .unwrap();
    let folding = store_b.index.clone();
    let follow = open(&broker).await;
    tokio::spawn(async move { index::follow(&follow, folding).await });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cache_addr = listener.local_addr().unwrap();
    let (ep_b, lookup_b) = endpoint().await;
    lookup_b.add_endpoint_info(host.clone());
    // A peer nobody is listening on, ahead of the one that holds the blob:
    // the read-through tries the list in order, not its head alone.
    let dead = SecretKey::from_bytes(&[7u8; 32]).public();
    let watching = hosts(
        vec![dead, host.id],
        SecretKey::from_bytes(&[9u8; 32]).public(),
    );
    assert!(!watching.peers().hosting());
    let the_cache = cache::Cache::new(store_b.clone(), store_b.downloader(&ep_b), watching);
    tokio::spawn(cache::serve(listener, the_cache));

    let (status, body) = get(cache_addr, "/nix-cache-info").await;
    assert_eq!(status, 200);
    assert_eq!(body, b"StoreDir: /nix/store\nPriority: 30\n");

    // The narinfo appears once the fold catches the path info up.
    until("narinfo never appeared", async || {
        get(cache_addr, &format!("/{store_hash}.narinfo")).await.0 == 200
    })
    .await;
    let (_, body) = get(cache_addr, &format!("/{store_hash}.narinfo")).await;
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
    let (status, body) = get(cache_addr, &format!("/nar/{}.nar", tag.hash)).await;
    assert_eq!(status, 200);
    assert_eq!(body, nar);
    assert!(store_b.blobs.blobs().has(tag.hash).await.unwrap());
}

// A closure is one object. A joining object host fetches the whole thing —
// every member nar and the hash sequence naming them — over one connection to
// the peer that holds it, not one per blob.
#[tokio::test(flavor = "multi_thread")]
async fn a_joining_host_fetches_a_closure_over_one_connection_per_peer() {
    let broker = Broker::start();

    // Host A built the closure: eight nars and the sequence over them.
    let dir_a = tempfile::tempdir().unwrap();
    let store_a = Store::open(
        dir_a.path(),
        Policy::new(dial(&broker), Retention::GraceDays(7)),
    )
    .await
    .unwrap();
    let members = members(&["a", "b", "c", "d", "f", "g", "h", "i"]);
    let closure = ingest(&store_a, &members).await;
    let blobs: Vec<Hash> = closure
        .path_infos
        .iter()
        .map(|info| Hash::from(*info.blob.as_bytes()))
        .collect();

    let (ep_a, _lookup_a) = endpoint().await;
    let host_a = addr(&ep_a);
    let accepted = Arc::new(AtomicUsize::new(0));
    let _router_a = Router::builder(ep_a)
        .accept(
            crate::ALPN,
            Counted {
                inner: store_a.protocol(),
                accepted: accepted.clone(),
            },
        )
        .spawn();

    // The records: the path infos, then the Deploy naming the sequence.
    let log = open(&broker).await;
    log.publish_all(&closure.path_infos).await.unwrap();
    log.publish_all([&deploy(2, &path(&members[0].0), closure.blob)])
        .await
        .unwrap();

    // Host B is the other object host: empty store, the fold, one pull.
    let dir_b = tempfile::tempdir().unwrap();
    let store_b = Store::open(
        dir_b.path(),
        Policy::new(dial(&broker), Retention::GraceDays(7)),
    )
    .await
    .unwrap();
    let folding = store_b.index.clone();
    let follow = open(&broker).await;
    tokio::spawn(async move { index::follow(&follow, folding).await });
    until("the fold never rooted the closure", async || {
        !store_b.index.rooted().is_empty()
    })
    .await;

    let (ep_b, lookup_b) = endpoint().await;
    lookup_b.add_endpoint_info(host_a.clone());
    let watching = hosts(vec![host_a.id, ep_b.id()], ep_b.id());
    assert!(
        watching.peers().hosting(),
        "B reads its role out of the host list"
    );
    assert_eq!(watching.peers().others().len(), 1, "and never asks itself");
    let downloader = store_b.downloader(&ep_b);

    assert_eq!(
        replicate::sync(&store_b, &downloader, &watching)
            .await
            .unwrap(),
        1,
        "one closure, fetched once"
    );
    for blob in blobs.iter().chain([&closure.blob]) {
        assert!(
            store_b.blobs.blobs().has(*blob).await.unwrap(),
            "the whole closure arrived"
        );
    }
    assert_eq!(
        accepted.load(Ordering::SeqCst),
        1,
        "a closure of {} blobs is one connection, not one per blob",
        blobs.len()
    );

    // A second pass fetches nothing: the host converged, and asks nobody.
    assert_eq!(
        replicate::sync(&store_b, &downloader, &watching)
            .await
            .unwrap(),
        0
    );
    assert_eq!(accepted.load(Ordering::SeqCst), 1);

    // The mark keeps every member and the sequence naming them, and takes a
    // blob no record names.
    let stray = store_b
        .blobs
        .add_bytes(b"stray".to_vec())
        .temp_tag()
        .await
        .unwrap();
    let keep = mark(&broker, Retention::GraceDays(7)).await.unwrap();
    for blob in blobs.iter().chain([&closure.blob]) {
        assert!(keep.contains(blob));
    }
    assert!(!keep.contains(&stray.hash()));
    assert_eq!(keep.len(), blobs.len() + 1);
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
    let store_hash = "a".repeat(32);
    let closure = ingest(&store, &members(&["a"])).await;
    let rooted = Hash::from(*closure.path_infos[0].blob.as_bytes());
    let toplevel = path(&store_hash);
    log.publish_all(&closure.path_infos).await.unwrap();
    log.publish_all([&deploy(2, &toplevel, closure.blob)])
        .await
        .unwrap();
    let keep = mark(&broker, Retention::GraceDays(7))
        .await
        .expect("a mark at its fixpoint");
    assert_eq!(keep, [rooted, closure.blob].into_iter().collect());

    // Two Deploys naming closures whose path info never arrives: the log
    // carries a rooting Deploy whose closure it does not describe. A record
    // the fold could not read is the same state and no longer reachable, since
    // a `PathInfo` is parsed before it is published.
    let ghosts = ["z".repeat(32), "d".repeat(32)];
    for (host, ghost) in [3u8, 4].into_iter().zip(&ghosts) {
        log.publish_all([&deploy(host, &path(ghost), closure.blob)])
            .await
            .unwrap();
    }
    let refusal = mark(&broker, Retention::GraceDays(7))
        .await
        .expect_err("the mark answered on a state the log does not describe")
        .to_string();
    for named in ghosts
        .iter()
        .map(String::as_str)
        .chain(["commit a revision to main"])
    {
        assert!(refusal.contains(named), "{refusal}");
    }

    // A newer Deploy per host clears it. The superseded ones stay inside the
    // grace window, where a walk that cannot finish costs the window alone.
    for host in [3, 4] {
        log.publish_all([&deploy(host, &toplevel, closure.blob)])
            .await
            .unwrap();
    }
    let keep = mark(&broker, Retention::GraceDays(7))
        .await
        .expect("a newer Deploy clears the refusal");
    assert_eq!(keep, [rooted, closure.blob].into_iter().collect());
}

// A blob is rooted only once the record naming it is on the log, and until then
// the ingest's own pin is the whole of its protection. iroh calls the protect
// callback and reads its roots only afterwards, so a sweep whose replay
// finished before a build published anything must still keep what that build
// wrote. This drives the real GC loop: the protect callback, the mark and the
// sweep itself.
#[tokio::test(flavor = "multi_thread")]
async fn sweep_keeps_a_closure_the_ingest_pins_before_its_records_land() {
    let broker = Broker::start();
    let log = open(&broker).await;

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        dir.path(),
        Policy::new(dial(&broker), Retention::GraceDays(7)).sweeping(Duration::from_millis(200)),
    )
    .await
    .unwrap();

    // A rooted closure, so the fold completes and the sweep is not aborted by
    // a held deploy.
    let store_hash = "a".repeat(32);
    let rooted = ingest(&store, &members(&["a"])).await;
    log.publish_all(&rooted.path_infos).await.unwrap();
    log.publish_all([&deploy(2, &path(&store_hash), rooted.blob)])
        .await
        .unwrap();

    // A build in flight: the closure is ingested and pinned, and no record
    // naming any of it has been published.
    let fresh = ingest(&store, &members(&["b"])).await;
    let member = Hash::from(*fresh.path_infos[0].blob.as_bytes());

    // A blob nothing pins and no record names: the sweep's own evidence.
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
    for blob in [fresh.blob, member] {
        assert!(
            store.blobs.blobs().has(blob).await.unwrap(),
            "the sweep deleted a closure the ingest pinned and no host can fetch back"
        );
    }
    assert!(store.blobs.blobs().has(rooted.blob).await.unwrap());

    // The pin released and the records never published: the next sweep takes
    // it, because nothing on the log describes it.
    drop(fresh);
    let deadline = Instant::now() + Duration::from_secs(30);
    while store.blobs.blobs().has(member).await.unwrap() {
        assert!(
            Instant::now() < deadline,
            "an abandoned ingest kept its bytes forever"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

// A toplevel the log holds no path info for strands the closure below it: the
// walk cannot traverse a path info the fold never held, so the referenced path
// is never kept. Under `Retention::Rooted` no grace window stands behind it,
// and a sweep on that mark deletes bytes the running generation references.
#[tokio::test(flavor = "multi_thread")]
async fn sweep_keeps_the_closure_under_a_toplevel_the_log_does_not_describe() {
    let broker = Broker::start();
    let log = open(&broker).await;

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        dir.path(),
        Policy::new(dial(&broker), Retention::Rooted).sweeping(Duration::from_millis(200)),
    )
    .await
    .unwrap();

    // The referenced path: well formed, folded, and its bytes here.
    let referenced = store
        .blobs
        .add_bytes(b"needed by the running generation".to_vec())
        .temp_tag()
        .await
        .unwrap();
    let below = "b".repeat(32);
    log.publish_all([&PathInfo {
        references: vec![],
        ..path_info(&below, referenced.hash(), 32)
    }])
    .await
    .unwrap();
    let referenced = referenced.hash();

    // The toplevel the Deploy roots: no path info for it ever lands, so the
    // walk stops at it and never reaches the path below.
    let toplevel = path(&"a".repeat(32));
    log.publish_all([&deploy(2, &toplevel, Hash::new(b"a sequence nobody holds"))])
        .await
        .unwrap();

    // A blob nothing pins and no record names: the sweep's own evidence.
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
            store.blobs.blobs().has(referenced).await.unwrap(),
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
    let refusal = mark(&broker, Retention::Rooted)
        .await
        .expect_err("a partial mark")
        .to_string();
    for named in [toplevel.to_string().as_str(), "commit a revision to main"] {
        assert!(refusal.contains(named), "{refusal}");
    }
}

// A mark that read no deploy cannot tell a log with nothing to root from a
// log that lost the records that rooted everything, and the second is what an
// ungraceful stop or an operator's wipe leaves. The deploys root the whole
// store, so a sweep on that mark deletes every blob this host holds: it
// refuses instead, and the sweep never begins.
#[tokio::test(flavor = "multi_thread")]
async fn a_mark_that_read_no_deploy_refuses_and_the_sweep_keeps_every_blob() {
    let broker = Broker::start();

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        dir.path(),
        Policy::new(dial(&broker), Retention::Rooted).sweeping(Duration::from_millis(200)),
    )
    .await
    .unwrap();

    // Two blobs no tag pins and no record names: the refusal is the whole of
    // what stands between them and the sweep.
    let mut blobs = Vec::new();
    for bytes in [b"one".to_vec(), b"two".to_vec()] {
        let pin = store.blobs.add_bytes(bytes).temp_tag().await.unwrap();
        blobs.push(pin.hash());
    }

    let refusal = mark(&broker, Retention::Rooted)
        .await
        .expect_err("a mark that read no deploy")
        .to_string();
    assert!(refusal.contains("at least one deploy"), "{refusal}");
    assert!(refusal.contains("commit a revision to main"), "{refusal}");

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        for blob in &blobs {
            assert!(
                store.blobs.blobs().has(*blob).await.unwrap(),
                "a sweep ran on a log that named no deploy"
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

// The index is the one fold shared between rounds, and a round replays from
// offset zero. Offsets are the broker's own, so a wiped log restarts them: a
// state carried across the round would keep the record at the higher offset
// and answer with it forever, while the sweep's own fresh replay answered
// otherwise. The round empties what it replays into.
#[tokio::test(flavor = "multi_thread")]
async fn a_round_after_a_wipe_answers_from_the_log_that_is_there() {
    let mut broker = Broker::start();
    let store_hash = "a".repeat(32);
    let digest = store_hash.parse().expect("a store path digest");
    let wiped = Hash::new(b"the blob the wiped log named");
    let fresh = Hash::new(b"the blob the fresh log names");

    let log = open(&broker).await;
    // Three records, so the newest stands above every offset a fresh log
    // assigns.
    for _ in 0..3 {
        log.publish_all([&path_info(&store_hash, wiped, 1)])
            .await
            .unwrap();
    }

    let index = index::Index::default();
    let round = tokio::spawn({
        let index = index.clone();
        async move { index::follow(&log, index).await }
    });
    until("the first round folded the log", async || {
        index.blob(&digest) == Some(wiped)
    })
    .await;

    broker.wipe();
    open(&broker)
        .await
        .publish_all([&path_info(&store_hash, fresh, 1)])
        .await
        .unwrap();
    // The round dies on the rewind, as every reader's does.
    round.await.unwrap().expect_err("a round on a wiped log");

    let log = open(&broker).await;
    let _second = tokio::spawn({
        let index = index.clone();
        async move { index::follow(&log, index).await }
    });
    until("the second round answers from the fresh log", async || {
        index.blob(&digest) == Some(fresh)
    })
    .await;
}

// A host's store is written by its own ingest and its own pull. The object
// wire is iroh-blobs' own, and that protocol carries a push request whose
// handler writes into the store it is served from, so a peer that dials the
// ALPN would otherwise write arbitrary blobs into any host.
//
// The pushing side stops its receive stream before it writes and answers with
// empty stats either way, so what the refusal is read off is the store.
#[tokio::test(flavor = "multi_thread")]
async fn a_push_onto_the_object_wire_is_refused_and_writes_nothing() {
    let broker = Broker::start();

    // The host under test, serving the object wire as the daemon routes it.
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), Policy::new(dial(&broker), Retention::Rooted))
        .await
        .unwrap();
    let mine = store
        .blobs
        .add_bytes(b"bytes this host holds".to_vec())
        .await
        .unwrap();
    let (host, _lookup) = endpoint().await;
    let to = addr(&host);
    let router = Router::builder(host)
        .accept(crate::ALPN, store.protocol())
        .spawn();

    // The peer, holding bytes of its own and dialing the wire.
    let dir_peer = tempfile::tempdir().unwrap();
    let peer = Store::open(
        dir_peer.path(),
        Policy::new(dial(&broker), Retention::Rooted),
    )
    .await
    .unwrap();
    let theirs = peer
        .blobs
        .add_bytes(b"bytes nobody asked for".to_vec())
        .await
        .unwrap();
    let (ep_peer, _lookup_peer) = endpoint().await;

    // The push runs on a clone, so this scope holds the connection open past
    // the call: what ends the import is the provider refusing it, not the last
    // handle dropping and closing the connection under a transfer still going.
    let connection = ep_peer.connect(to.clone(), crate::ALPN).await.unwrap();
    peer.blobs
        .remote()
        .execute_push(
            connection.clone(),
            PushRequest::from(GetRequest::blob(theirs.hash)),
        )
        .await
        .ok();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(
        !store.blobs.blobs().has(theirs.hash).await.unwrap(),
        "a push wrote into the host's store"
    );

    // And the same wire still serves what the host is asked for, so what the
    // refusal narrowed is writes alone.
    let connection = ep_peer.connect(to, crate::ALPN).await.unwrap();
    peer.blobs
        .remote()
        .fetch(connection, mine.hash)
        .await
        .expect("a read is served");
    assert!(peer.blobs.blobs().has(mine.hash).await.unwrap());

    router.shutdown().await.unwrap();
}
