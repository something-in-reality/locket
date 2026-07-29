//! The loop proof: an ephemeral broker, an ephemeral postgres, the real template component,
//! and the production consume loop. Publish three readings, run with `take = 3`, and prove
//! commit-on-Ok advanced the offset, rows landed, and the produced topic filled.

use std::num::NonZeroU64;
use std::path::PathBuf;
use std::time::Duration;

use belmont_log::fixture::Broker;
use belmont_log::{At, Cursor, Log, ROOT_USER};
use futures_util::StreamExt;
use runtime::consume::{self, Outcome};
use runtime::harness::{database::Ephemeral, messages};
use runtime::host::{self, AppHost, Database, Sink, Stdout, database::Connector};
use runtime::manifest::Manifest;

#[tokio::test]
async fn loop_proof() {
    let component = PathBuf::from(
        std::env::var("RUNTIME_TEST_COMPONENT")
            .expect("RUNTIME_TEST_COMPONENT: component .wasm path"),
    );
    // The contract as a host receives it — a built directory, not a checkout: the
    // workspace source a gate compiles from carries no app.toml, .proto or .sql.
    let template = PathBuf::from(
        std::env::var("RUNTIME_TEST_CONTRACT").expect("RUNTIME_TEST_CONTRACT: app contract dir"),
    );
    let manifest = Manifest::load(&template).unwrap();
    let pool = messages::compile(&template.join("interface/messages"))
        .unwrap()
        .expect("the template declares messages");
    let schema = std::fs::read_to_string(template.join("interface/schema/schema.sql")).unwrap();

    let broker = Broker::start();
    let log = Log::open_as(
        At::Local(broker.addr.to_string()),
        ROOT_USER,
        Broker::CREDENTIAL,
    )
    .await
    .unwrap();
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
        &component,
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
