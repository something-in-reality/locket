//! The mesh proof: iggy's wire over an iroh stream end to end — a scratch
//! broker, a hand-rolled at-home bridge, and `Log::open_mesh_as` publishing,
//! consuming, and committing between two in-process endpoints. Ignored by
//! default; `IGGY_SERVER` names the broker binary.

use std::net::SocketAddr;

use event_log::fixture::Broker;
use event_log::{ALPN, Cursor, Log, ROOT_USER};
use futures_util::StreamExt;
use iroh::{Endpoint, RelayMode, endpoint::presets};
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

#[derive(Clone, PartialEq, prost::Message)]
struct Ping {
    #[prost(string, tag = "1")]
    host: String,
    #[prost(uint64, tag = "2")]
    generation: u64,
}

impl prost::Name for Ping {
    const NAME: &'static str = "Ping";
    const PACKAGE: &'static str = "test";
}

async fn member() -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "needs iggy-server; IGGY_SERVER names the binary"]
async fn publish_consume_commit_across_the_mesh() {
    let broker = Broker::start();
    let home = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await
        .unwrap();
    let to = home.addr();
    tokio::spawn(bridge(home, broker.addr));

    let log = Log::open_mesh_as(member().await, to.clone(), ROOT_USER, Broker::CREDENTIAL)
        .await
        .unwrap();
    let (topic, consumer) = ("mesh-test", "meshee");
    for generation in [1, 2] {
        let ping = Ping {
            host: "a".into(),
            generation,
        };
        log.publish(topic, &ping).await.unwrap();
    }

    let stream = log.consume(consumer, topic, Cursor::Resume).unwrap();
    futures_util::pin_mut!(stream);
    let first = stream.next().await.unwrap().unwrap();
    assert_eq!(first.decode::<Ping>().unwrap().generation, 1);
    log.commit(consumer, topic, first.offset).await.unwrap();

    // A fresh mesh connection resumes past the committed offset.
    let log = Log::open_mesh_as(member().await, to, ROOT_USER, Broker::CREDENTIAL)
        .await
        .unwrap();
    let stream = log.consume(consumer, topic, Cursor::Resume).unwrap();
    futures_util::pin_mut!(stream);
    let second = stream.next().await.unwrap().unwrap();
    assert_eq!(second.decode::<Ping>().unwrap().generation, 2);
}
