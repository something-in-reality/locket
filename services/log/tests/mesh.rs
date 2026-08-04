//! The mesh test: the broker's wire over an iroh stream end to end — a
//! scratch broker, the log host's front in front of it, and `Log::open` at
//! `At::Mesh` publishing, folding and committing between two in-process
//! endpoints. The client presents nothing; the front logs the carried stream
//! in.

use belmont_log::fixture::Broker;
use belmont_log::{ALPN, At, Bridge, Cursor, Fold, Log};
use futures_util::StreamExt;
use iroh::{Endpoint, RelayMode, endpoint::presets};
use mesh::Handlers;
use protocol::{Outcome, STATUS, Status};

fn status(host: &str) -> Status {
    Status::of(host, "/nix/store/rev-1-toplevel", Outcome::Switched, "")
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
    for host in ["a", "b"] {
        log.publish(STATUS, &status(host)).await.unwrap();
    }

    // The platform's read, across the mesh: a replay folded into a state.
    let seen = Fold::new(Vec::new())
        .on::<Status>(STATUS, |seen: &mut Vec<String>, fact| {
            seen.push(fact.message.host)
        })
        .replay(&log)
        .await
        .unwrap();
    assert_eq!(seen, ["a", "b"]);

    let consumer = "meshee";
    let stream = log.consume(consumer, STATUS, Cursor::Resume).unwrap();
    futures_util::pin_mut!(stream);
    let first = stream.next().await.unwrap();
    assert_eq!(first.decode::<Status>().unwrap().host, "a");
    log.commit(consumer, STATUS, first.offset).await.unwrap();

    // A fresh mesh connection resumes past the committed offset.
    let log = Log::open(At::Mesh(host().await, to)).await.unwrap();
    let stream = log.consume(consumer, STATUS, Cursor::Resume).unwrap();
    futures_util::pin_mut!(stream);
    let second = stream.next().await.unwrap();
    assert_eq!(second.decode::<Status>().unwrap().host, "b");

    router.shutdown().await.unwrap();
}
