//! The loop proof: an ephemeral broker, an ephemeral postgres, the real template component,
//! and the production consume loop. Publish three readings, run with `take = 3`, and prove
//! commit-on-Ok advanced the offset, rows landed, and the produced topic filled. Ignored by
//! default — wired by `tests/loop-proof.sh`.

use std::net::TcpListener;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use event_log::{Cursor, Log};
use futures_util::StreamExt;
use runtime::consume::{self, Outcome};
use runtime::harness::{database::Ephemeral, messages};
use runtime::host::{self, AppHost, Database, Sink, Source, Stdout, database::Connector};
use runtime::manifest::Manifest;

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
#[ignore = "needs iggy-server + postgres + a built component; run via tests/loop-proof.sh"]
async fn loop_proof() {
    let component = PathBuf::from(
        std::env::var("RUNTIME_TEST_COMPONENT")
            .expect("RUNTIME_TEST_COMPONENT: component .wasm path"),
    );
    let template = Path::new(env!("CARGO_MANIFEST_DIR")).join("../template/app");
    let manifest = Manifest::load(&template).unwrap();
    let pool = messages::compile(&template.join("interface/messages"))
        .unwrap()
        .expect("the template declares messages");
    let schema = std::fs::read_to_string(template.join("interface/schema/schema.sql")).unwrap();

    let broker = start_broker();
    let log = Log::open(&broker.addr).await.unwrap();
    for (site, kwh) in [("site-a", 40), ("site-a", 2), ("site-b", 7)] {
        let descriptor = messages::descriptor(&pool, "template.Reading").unwrap();
        let payload =
            messages::encode(descriptor, &format!("site: \"{site}\" kwh: {kwh}")).unwrap();
        log.publish_raw(
            "readings",
            payload,
            Some(&messages::content_type("template.Reading")),
        )
        .await
        .unwrap();
    }

    let postgres = Ephemeral::start().await.unwrap();
    postgres.recreate(&manifest.name, &schema).await.unwrap();

    let engine = host::engine().unwrap();
    consume::tick(&engine);
    let host = AppHost::load(
        &engine,
        &Source::Path(component),
        Sink::Log(log.clone()),
        manifest.produce.clone(),
        Some(Database {
            role: manifest.database.unwrap(),
            connector: Connector::Socket {
                dir: postgres.socket.clone(),
                database: manifest.name.clone(),
            },
        }),
        Stdout::Inherit,
    )
    .unwrap();

    // Commit-on-Ok: three clean handles must commit three offsets.
    let app = "loop-proof";
    match consume::run(app, &log, &host, &manifest.consume, NonZeroU64::new(3))
        .await
        .unwrap()
    {
        Outcome::Completed { handled } => assert_eq!(handled, 3),
        Outcome::Parked { topic, offset } => panic!("parked at {topic}@{offset}"),
    }

    // The projection landed and the produced topic filled through the granted door.
    let dump = postgres.dump(&manifest.name).await.unwrap();
    assert!(dump.contains("site=\"site-a\""), "rows projected:\n{dump}");
    assert_eq!(log.replay("totals").await.unwrap().len(), 3);

    // The offset advanced past all three: a fresh resume yields nothing until the timeout
    // (redelivery would return immediately).
    let stream = log.consume(app, "readings", Cursor::Resume).unwrap();
    futures_util::pin_mut!(stream);
    let redelivered = tokio::time::timeout(Duration::from_secs(2), stream.next()).await;
    assert!(redelivered.is_err(), "committed offset must not redeliver");
}
