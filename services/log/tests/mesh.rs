//! The mesh test: the broker's wire over an iroh stream end to end — a
//! scratch broker, the log host's front in front of it, and `Log::open` at
//! `At::Mesh` publishing, folding and committing between two in-process
//! endpoints. The client presents nothing; the front logs the carried stream
//! in.

use belmont_log::fixture::Broker;
use belmont_log::{ALPN, At, Bridge, Cursor, Fold, Log};
use futures_util::StreamExt;
use iroh::{Endpoint, RelayMode, endpoint::presets};
use mesh::{EndpointId, Handlers};
use protocol::{Event, Outcome, Status, event};

fn endpoint(n: u8) -> EndpointId {
    iroh::SecretKey::from_bytes(&[n; 32]).public()
}

fn switched(host: u8) -> Event {
    Status::of(&endpoint(host), vec![host; 32], Outcome::Switched, "").into()
}

/// The endpoint a record's Status names, or `None` when the event carries
/// another family.
fn reported(record: &belmont_log::Record<Event>) -> Option<EndpointId> {
    match &record.payload.kind {
        Some(event::Kind::Status(status)) => status.endpoint().ok(),
        Some(
            event::Kind::Head(_)
            | event::Kind::Build(_)
            | event::Kind::Deploy(_)
            | event::Kind::Refusal(_),
        ) => None,
        None => None,
    }
}

async fn host() -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await
        .unwrap()
}

#[tokio::test]
async fn publish_fold_and_commit_across_the_mesh() {
    let broker = Broker::start();
    let server = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await
        .unwrap();
    let to = server.addr();
    let router = Handlers::new()
        .route(ALPN, Bridge::to(broker.addr, Broker::account()))
        .serve(server)
        .unwrap();

    let log = Log::open(At::Mesh(host().await, to.clone())).await.unwrap();
    for host in [1, 2] {
        log.publish(&switched(host)).await.unwrap();
    }

    // The platform's read, across the mesh: a replay folded into a state.
    let seen = Fold::new(Vec::new())
        .on::<Event>(|seen: &mut Vec<EndpointId>, record| seen.extend(reported(&record)))
        .replay(&log)
        .await
        .unwrap();
    assert_eq!(seen, [endpoint(1), endpoint(2)]);

    let consumer = "meshee";
    let stream = log.consume::<Event>(consumer, Cursor::Resume).unwrap();
    futures_util::pin_mut!(stream);
    let first = stream.next().await.unwrap().parse::<Event>().unwrap();
    assert_eq!(reported(&first), Some(endpoint(1)));
    log.commit::<Event>(consumer, first.offset).await.unwrap();

    // A fresh mesh connection resumes past the committed offset.
    let log = Log::open(At::Mesh(host().await, to)).await.unwrap();
    let stream = log.consume::<Event>(consumer, Cursor::Resume).unwrap();
    futures_util::pin_mut!(stream);
    let second = stream.next().await.unwrap();
    assert_eq!(
        reported(&second.parse::<Event>().unwrap()),
        Some(endpoint(2))
    );

    router.shutdown().await.unwrap();
}
