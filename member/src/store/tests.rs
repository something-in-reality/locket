//! The store proof: two in-process members' worth of machinery — a blob
//! ingested on endpoint A, its fact published through a scratch broker, the
//! fold and cache booted on endpoint B, and the nar read back byte-equal
//! through B's cache via mesh read-through. Ignored by default; `IGGY_SERVER`
//! names the broker binary, as in event-log/tests/mesh.rs.

use std::net::{SocketAddr, TcpListener as StdTcpListener};
use std::process::{Child, Command};
use std::str::FromStr;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use event_log::{Log, ROOT_USER};
use iroh::protocol::Router;
use iroh::{Endpoint, RelayMode, endpoint::presets};
use iroh_blobs::Hash;
use palm::converge::protocol::{self, Deploy, PathInfo};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::{Store, cache, fold, gc, replicate};

/// A scratch broker on a private port, torn down on drop.
struct Broker {
    child: Child,
    addr: SocketAddr,
    _data: tempfile::TempDir,
}

impl Drop for Broker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    StdTcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn start_broker() -> Broker {
    let server = std::env::var("IGGY_SERVER").expect("IGGY_SERVER: path to the iggy-server binary");
    let data = tempfile::tempdir().unwrap();
    let port = free_port();
    let addr = format!("127.0.0.1:{port}");
    let child = Command::new(server)
        .env("IGGY_SYSTEM_PATH", data.path().join(".iggy"))
        .env("IGGY_TCP_ADDRESS", &addr)
        .env("IGGY_TCP_ENABLED", "true")
        .env("IGGY_HTTP_ENABLED", "false")
        .env("IGGY_QUIC_ENABLED", "false")
        .env("IGGY_WEBSOCKET_ENABLED", "false")
        .env("IGGY_ROOT_USERNAME", "iggy")
        .env("IGGY_ROOT_PASSWORD", "iggy")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn iggy-server");
    let deadline = Instant::now() + Duration::from_secs(30);
    while std::net::TcpStream::connect(&addr).is_err() {
        assert!(Instant::now() < deadline, "broker never bound {addr}");
        std::thread::sleep(Duration::from_millis(200));
    }
    Broker {
        child,
        addr: addr.parse().unwrap(),
        _data: data,
    }
}

async fn endpoint() -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await
        .unwrap()
}

/// One HTTP/1.0 GET: connection-close framing, so the body is
/// read-to-EOF — no chunked parsing in the test.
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

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs iggy-server; IGGY_SERVER names the binary"]
async fn the_cache_serves_a_fact_and_reads_the_nar_through_the_mesh() {
    let broker = start_broker();

    // Member A holds the blob and serves it on the vendored ALPN.
    let dir_a = tempfile::tempdir().unwrap();
    let store_a = Store::open(dir_a.path()).await.unwrap();
    let nar: Vec<u8> = b"nar bytes, fake but faithful ".repeat(1000);
    let tag = store_a.blobs.add_bytes(nar.clone()).await.unwrap();
    let ep_a = endpoint().await;
    let holder = ep_a.addr();
    let _router_a = Router::builder(ep_a)
        .accept(super::ALPN, store_a.protocol())
        .spawn();

    // The fact travels the log, never naming a location.
    let log = Log::open_as(&broker.addr.to_string(), ROOT_USER, "iggy")
        .await
        .unwrap();
    let store_hash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let fact = PathInfo {
        store_path: format!("/nix/store/{store_hash}-hello-1.0"),
        store_hash: store_hash.into(),
        nar_hash: "sha256-3HqjksZRNn6+KfY+8BAZXu3AmdR3Ndy+vlpYzw7wQi8=".into(),
        nar_size: nar.len() as u64,
        references: vec![format!("{store_hash}-hello-1.0")],
        signatures: vec!["cluster:c2ln".into()],
        ca: None,
        blob_hash: tag.hash.to_string(),
        blob_size: nar.len() as u64,
    };
    log.publish(protocol::CLOSURE, &fact).await.unwrap();

    // Member B: empty blob store, the fold, and the cache pointed at A.
    let dir_b = tempfile::tempdir().unwrap();
    let store_b = Store::open(dir_b.path()).await.unwrap();
    tokio::spawn(fold::run(log.clone(), store_b.index.clone()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let the_cache = cache::Cache::new(store_b.clone(), endpoint().await, Some(holder));
    tokio::spawn(cache::serve(listener, the_cache));

    let (status, body) = get(addr, "/nix-cache-info").await;
    assert_eq!(status, 200);
    assert_eq!(body, b"StoreDir: /nix/store\nPriority: 41\n");

    // The narinfo appears once the fold catches the fact up.
    let deadline = Instant::now() + Duration::from_secs(10);
    let narinfo = loop {
        let (status, body) = get(addr, &format!("/{store_hash}.narinfo")).await;
        if status == 200 {
            break String::from_utf8(body).unwrap();
        }
        assert!(Instant::now() < deadline, "narinfo never appeared");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(
        narinfo,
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
#[ignore = "needs iggy-server; IGGY_SERVER names the binary"]
async fn a_holder_replicates_the_rooted_blob_and_the_sweep_marks_it() {
    let broker = start_broker();

    // Member A holds the blob and serves it on the vendored ALPN.
    let dir_a = tempfile::tempdir().unwrap();
    let store_a = Store::open(dir_a.path()).await.unwrap();
    let nar: Vec<u8> = b"rooted bytes ".repeat(1000);
    let tag = store_a.blobs.add_bytes(nar.clone()).await.unwrap();
    let ep_a = endpoint().await;
    let holder = ep_a.addr();
    let _router_a = Router::builder(ep_a)
        .accept(super::ALPN, store_a.protocol())
        .spawn();

    // The log carries the fact and the Deploy that roots it.
    let log = Log::open_as(&broker.addr.to_string(), ROOT_USER, "iggy")
        .await
        .unwrap();
    let store_hash = "a".repeat(32);
    let store_path = format!("/nix/store/{store_hash}-hello-1.0");
    let fact = PathInfo {
        store_path: store_path.clone(),
        store_hash: store_hash.clone(),
        nar_hash: "sha256-AAAA".into(),
        nar_size: nar.len() as u64,
        references: vec![format!("{store_hash}-hello-1.0")],
        signatures: vec![],
        ca: None,
        blob_hash: tag.hash.to_string(),
        blob_size: nar.len() as u64,
    };
    log.publish(protocol::CLOSURE, &fact).await.unwrap();
    log.publish(
        protocol::DEPLOY,
        &Deploy {
            host: "b".into(),
            closure: store_path,
            rev: "r1".into(),
        },
    )
    .await
    .unwrap();

    // Member B: a declared holder — empty store, the fold, then one
    // replication pass once the fold roots the blob.
    let dir_b = tempfile::tempdir().unwrap();
    let store_b = Store::open(dir_b.path()).await.unwrap();
    tokio::spawn(fold::run(log.clone(), store_b.index.clone()));
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_micros() as u64
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let live = store_b.index.read().unwrap().liveness(0, now());
        if live.rooted.contains(&store_hash) {
            break;
        }
        assert!(Instant::now() < deadline, "the fold never rooted the blob");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let ep_b = endpoint().await;
    let sources = [holder];
    let fetched = replicate::sync(&store_b, &ep_b, &sources).await.unwrap();
    assert_eq!(fetched, 1);
    assert!(store_b.blobs.blobs().has(tag.hash).await.unwrap());
    let root = store_b
        .blobs
        .tags()
        .get(gc::root_tag(&tag.hash))
        .await
        .unwrap()
        .expect("the replica carries its root tag");
    assert_eq!(root.hash, tag.hash);
    // A second pass fetches nothing: the holder converged.
    assert_eq!(replicate::sync(&store_b, &ep_b, &sources).await.unwrap(), 0);

    // The sweep's mark folds the same log and keeps the rooted blob.
    const GRACE: u64 = 7 * 86_400_000_000;
    let sweep = gc::Sweep {
        log: log.clone(),
        blobs: store_b.blobs.clone(),
        grace: GRACE,
    };
    let keep = gc::mark(sweep.clone()).await.unwrap();
    assert!(keep.contains(&tag.hash));
    // An unrelated blob B cached earlier stays only through grace; here it
    // has no fact at all, so the mark neither keeps nor tags it.
    let stray = store_b.blobs.add_bytes(b"stray".to_vec()).await.unwrap();
    let keep = gc::mark(sweep.clone()).await.unwrap();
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
    let hash = Hash::from_str(&fact.blob_hash).unwrap();
    assert_eq!(keep.iter().collect::<Vec<_>>(), vec![&hash]);

    // A Deploy naming a closure whose facts never arrived HOLDS: the fold
    // cannot complete, and the sweep aborts by construction.
    log.publish(
        protocol::DEPLOY,
        &Deploy {
            host: "c".into(),
            closure: format!("/nix/store/{}-ghost", "z".repeat(32)),
            rev: "r2".into(),
        },
    )
    .await
    .unwrap();
    let err = gc::mark(sweep).await.unwrap_err();
    assert!(err.to_string().contains("await facts"), "{err:#}");
}
