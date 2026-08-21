//! The mesh test: the broker's wire over an iroh stream end to end. A scratch
//! broker, the log host's front in front of it, and `Log::open` at `At::Mesh`
//! publishing and folding between two in-process endpoints. The client
//! presents nothing; the front logs the carried stream in.

use belmont_log::fixture::Broker;
use belmont_log::{ALPN, At, Bridge, Fold, Log};
use identity::EndpointId;
use iroh::{Endpoint, RelayMode, endpoint::presets};
use mesh::Handlers;
use protocol::{Event, Status, event, status::Outcome};

// Returns the endpoint id derived from the one-byte key `n`.
fn endpoint(n: u8) -> EndpointId {
    iroh::SecretKey::from_bytes(&[n; 32]).public()
}

// Returns a Status event reporting `host` switched.
fn switched(host: u8) -> Event {
    Status::new(&endpoint(host), vec![host; 32], Outcome::Switched, "").into()
}

// Returns the endpoint a record's Status names, or `None` when the event
// carries another message type.
fn reported(record: &belmont_log::Record<Event>) -> Option<EndpointId> {
    match &record.payload.kind {
        Some(event::Kind::Status(status)) => status.endpoint().ok(),
        Some(
            event::Kind::Head(_)
            | event::Kind::Build(_)
            | event::Kind::Deploy(_)
            | event::Kind::Refusal(_),
        )
        | None => None,
    }
}

// Returns a relayless endpoint on loopback.
async fn host() -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await
        .unwrap()
}

// Returns the endpoints every Status on the log names, folded out of a
// replay.
async fn folded(log: &Log) -> Vec<EndpointId> {
    Fold::new(Vec::new())
        .on::<Event>(|seen: &mut Vec<EndpointId>, record| seen.extend(reported(&record)))
        .replay(log)
        .await
        .unwrap()
}

#[tokio::test]
async fn publish_and_fold_across_the_mesh() {
    let broker = Broker::start();
    let server = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await
        .unwrap();
    let to = server.addr();
    let router = Handlers::new()
        .route(ALPN, Bridge::new(broker.addr, Broker::account()))
        .serve(server)
        .unwrap();

    let log = Log::open(At::Mesh(host().await, to.clone())).await.unwrap();
    for host in [1, 2] {
        log.publish(&switched(host)).await.unwrap();
    }

    // The platform's read, across the mesh: a replay folded into a state.
    assert_eq!(folded(&log).await, [endpoint(1), endpoint(2)]);

    // A fresh mesh connection folds the same log: a reader's recovery is the
    // replay, so a second connection derives what the first one did.
    let log = Log::open(At::Mesh(host().await, to)).await.unwrap();
    assert_eq!(folded(&log).await, [endpoint(1), endpoint(2)]);

    router.shutdown().await.unwrap();
}
