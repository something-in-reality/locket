//! The mesh proof: the broker's wire over an iroh stream end to end — a
//! scratch broker, a hand-rolled at-home bridge, and `Log::open_as` at
//! `At::Mesh` publishing, folding and committing between two in-process
//! endpoints.

use std::net::SocketAddr;

use belmont_log::fixture::Broker;
use belmont_log::{ALPN, At, Cursor, Fold, Log, ROOT_USER};
use futures_util::StreamExt;
use iroh::{Endpoint, RelayMode, endpoint::presets};
use protocol::{STATUS, Status};
use tokio::net::TcpStream;

/// The at-home adapter, hand-rolled: accept the log ALPN and pipe each bidi
/// stream to the broker's loopback socket.
async fn bridge(endpoint: Endpoint, broker: SocketAddr) {
    while let Some(incoming) = endpoint.accept().await {
        tokio::spawn(async move {
            let Ok(connection) = incoming.await else {
                return;
            };
            while let Ok((send, recv)) = connection.accept_bi().await {
                tokio::spawn(async move {
                    if let Ok(mut tcp) = TcpStream::connect(broker).await {
                        let mut stream = tokio::io::join(recv, send);
                        tokio::io::copy_bidirectional(&mut tcp, &mut stream)
                            .await
                            .ok();
                    }
                });
            }
        });
    }
}

fn status(host: &str) -> Status {
    Status {
        host: host.into(),
        closure: "/nix/store/rev-1-toplevel".into(),
        ok: true,
        detail: String::new(),
    }
}

async fn member() -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await
        .unwrap()
}

#[tokio::test]
async fn publish_fold_and_commit_across_the_mesh() {
    let broker = Broker::start();
    let home = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await
        .unwrap();
    let to = home.addr();
    tokio::spawn(bridge(home, broker.addr));

    let log = Log::open_as(
        At::Mesh(member().await, to.clone()),
        ROOT_USER,
        Broker::CREDENTIAL,
    )
    .await
    .unwrap();
    for host in ["a", "b"] {
        log.publish(STATUS, &status(host)).await.unwrap();
    }

    // The plane's read, across the mesh: a replay folded into a state.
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
    let log = Log::open_as(At::Mesh(member().await, to), ROOT_USER, Broker::CREDENTIAL)
        .await
        .unwrap();
    let stream = log.consume(consumer, STATUS, Cursor::Resume).unwrap();
    futures_util::pin_mut!(stream);
    let second = stream.next().await.unwrap();
    assert_eq!(second.decode::<Status>().unwrap().host, "b");
}
