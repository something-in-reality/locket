//! The loop proof: an ephemeral Iggy broker + the real template component + runtimed's consume loop.
//! Publish three events, run the loop with `take = 3`, and prove commit-on-Ok advanced the offset (a
//! resume redelivers nothing). Ignored by default — it needs `iggy-server` and a built component, both
//! wired by `tests/loop-proof.sh`; the workspace gate runs the pure `step`/config tests instead.

use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use event_log::{Cursor, Log};
use futures::StreamExt;
use runtime::consume::{self, Outcome};
use runtime::host::Runtime;

/// A scratch broker on a private port, torn down on drop. Never the cluster's :8012.
struct Broker {
    child: Child,
    addr: String,
    _data: tempfile::TempDir,
}

impl Drop for Broker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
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
    // WebSocket off: it collides on a fixed port and its critical-task failure aborts metadata init.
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
        addr,
        _data: data,
    }
}

#[tokio::test]
#[ignore = "needs iggy-server + a built component; run via tests/loop-proof.sh"]
async fn loop_proof() {
    let component = PathBuf::from(
        std::env::var("RUNTIME_TEST_COMPONENT")
            .expect("RUNTIME_TEST_COMPONENT: component .wasm path"),
    );
    let broker = start_broker();
    let log = Log::open(&broker.addr).await.unwrap();
    let (app, topic) = ("loop-proof", "events");

    for i in 0..3 {
        log.publish_raw(topic, format!("event {i}").into_bytes(), Some("text/plain"))
            .await
            .unwrap();
    }

    // Commit-on-Ok: three clean handles must commit three offsets.
    let runtime = Runtime::load(&component, log.clone(), Vec::new()).unwrap();
    match consume::run(app, &log, &runtime, topic, 3).await.unwrap() {
        Outcome::Completed { handled } => assert_eq!(handled, 3, "handler saw three events"),
        Outcome::Parked { offset } => panic!("parked at offset {offset}"),
    }

    // The offset advanced past all three: a fresh resume tails from the committed point and yields
    // nothing, so `next()` blocks until the timeout fires (redelivery would return immediately).
    let stream = log.consume(app, topic, Cursor::Resume).unwrap();
    futures::pin_mut!(stream);
    let redelivered = tokio::time::timeout(Duration::from_secs(2), stream.next()).await;
    assert!(redelivered.is_err(), "committed offset must not redeliver");
}
