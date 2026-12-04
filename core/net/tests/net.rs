//! Endpoints on loopback in process: admission of each connection by its peer and protocol, a
//! refusal reaching the dialer at once, and an operator's presentation before it connects.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use identity::{EndpointId, SecretKey, Signature};
use iroh::endpoint::{Connection, ConnectionError};
use iroh::protocol::{AcceptError, ProtocolHandler};
use net::{Admit, Alpn, Builder, Endpoint, Loopback, Open};

const ECHO: Alpn = Alpn::from_static("test/echo/1");
const OTHER: Alpn = Alpn::from_static("test/other/1");
const PRESENT: Alpn = Alpn::from_static("test/present/1");

/// Answers each stream with what it read.
#[derive(Debug, Clone)]
struct Echo;

impl ProtocolHandler for Echo {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let (mut send, mut recv) = connection.accept_bi().await?;
        let read = recv.read_to_end(64).await.map_err(AcceptError::from_err)?;
        send.write_all(&read).await.map_err(AcceptError::from_err)?;
        send.finish()?;
        connection.closed().await;
        Ok(())
    }
}

/// Admits the peers it holds on [`ECHO`], every peer on [`PRESENT`], and none on any other.
#[derive(Debug, Clone, Default)]
struct Admitted(Arc<Mutex<BTreeSet<EndpointId>>>);

impl Admit for Admitted {
    fn admits(&self, peer: &EndpointId, alpn: &Alpn) -> bool {
        *alpn == PRESENT || (*alpn == ECHO && self.0.lock().expect("the set").contains(peer))
    }
}

/// Holds each peer whose presented signature is `signer`'s over its id.
#[derive(Debug, Clone)]
struct Presentations(Admitted, SecretKey);

impl ProtocolHandler for Presentations {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let peer = connection.remote_id();
        let (mut send, mut recv) = connection.accept_bi().await?;
        let read = recv.read_to_end(64).await.map_err(AcceptError::from_err)?;
        let signature = <[u8; 64]>::try_from(read.as_slice()).map(|b| Signature::from_bytes(&b));
        if signature
            .is_ok_and(|signature| self.1.public().verify(peer.as_bytes(), &signature).is_ok())
        {
            self.0.0.lock().expect("the set").insert(peer);
            send.write_all(&[net::PRESENTED])
                .await
                .map_err(AcceptError::from_err)?;
        }
        send.finish()?;
        connection.closed().await;
        Ok(())
    }
}

/// Binds an endpoint on `network` under the key of `seed`.
async fn endpoint(
    network: &Loopback,
    seed: u8,
    build: impl FnOnce(Builder) -> Builder,
) -> Endpoint {
    let builder = Builder::new(SecretKey::from_bytes(&[seed; 32]), None).loopback(network);
    build(builder).bind().await.expect("an endpoint")
}

/// Sends `text` to `peer` on `alpn` from `endpoint`, and returns the answer.
async fn echo(endpoint: &Endpoint, peer: EndpointId, alpn: &Alpn) -> Option<Vec<u8>> {
    let connection = endpoint.connect(peer, alpn).await.ok()?;
    let (mut send, mut recv) = connection.open_bi().await.ok()?;
    send.write_all(b"ping").await.ok()?;
    send.finish().ok()?;
    recv.read_to_end(64).await.ok()
}

/// Returns whether `endpoint`'s connection to `peer` on `alpn` is refused: by [`Endpoint::connect`],
/// or by the close of the connection it returns.
async fn refused(endpoint: &Endpoint, peer: EndpointId, alpn: &Alpn) -> bool {
    match endpoint.connect(peer, alpn).await {
        Err(net::Error::Refused { peer: by, alpn: on }) => by == peer && on == *alpn,
        Err(_) => false,
        Ok(connection) => matches!(
            connection.closed().await,
            ConnectionError::ApplicationClosed(close) if close.error_code == net::NOT_ADMITTED
        ),
    }
}

// An endpoint bound without an admit refuses every peer, and one bound to admit any peer admits
// it; the refusal reaches the dialer at once, as the peer's close with `NOT_ADMITTED`.
#[tokio::test]
async fn an_endpoint_without_an_admit_refuses_at_once() {
    let network = Loopback::default();
    let closed = endpoint(&network, 7, |builder| builder).await;
    let open = endpoint(&network, 8, |builder| builder.admit(Open)).await;
    let routers = [&closed, &open].map(|host| host.router().accept(&ECHO, Echo).spawn());
    let peer = endpoint(&network, 9, |builder| builder).await;
    assert_eq!(
        echo(&peer, open.id(), &ECHO).await.as_deref(),
        Some(&b"ping"[..])
    );
    let started = Instant::now();
    assert!(refused(&peer, closed.id(), &ECHO).await);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    for router in routers {
        router.shutdown().await.expect("the router stops");
    }
}

// A peer its admit refuses is closed before the protocol reads it; once admitted, it reaches the
// protocol; a protocol its admit admits nobody on stays refused.
#[tokio::test]
async fn a_peer_reaches_the_protocols_its_admit_admits() {
    let network = Loopback::default();
    let admitted = Admitted::default();
    let host = endpoint(&network, 1, |builder| builder.admit(admitted.clone())).await;
    let router = host
        .router()
        .accept(&ECHO, Echo)
        .accept(&OTHER, Echo)
        .spawn();
    let peer = endpoint(&network, 2, |builder| builder).await;
    assert_eq!(echo(&peer, host.id(), &ECHO).await, None);
    admitted.0.lock().expect("the set").insert(peer.id());
    assert_eq!(
        echo(&peer, host.id(), &ECHO).await.as_deref(),
        Some(&b"ping"[..])
    );
    assert_eq!(echo(&peer, host.id(), &OTHER).await, None);
    router.shutdown().await.expect("the router stops");
}

// An operator presents its signature before its first connection to a host and connects; one
// whose signature fails is refused, and so is never connected.
#[tokio::test]
async fn an_operator_presents_before_it_connects() {
    let signer = SecretKey::from_bytes(&[9; 32]);
    let network = Loopback::default();
    let admitted = Admitted::default();
    let host = endpoint(&network, 3, |builder| builder.admit(admitted.clone())).await;
    let presentations = Presentations(admitted.clone(), signer.clone());
    let router = host
        .router()
        .accept(&ECHO, Echo)
        .accept(&PRESENT, presentations)
        .spawn();

    let key = SecretKey::from_bytes(&[4; 32]);
    let signature = signer.sign(key.public().as_bytes());
    let operator = Builder::new(key, None)
        .loopback(&network)
        .present(signature, PRESENT.clone());
    let operator = operator.bind().await.expect("an endpoint");
    assert_eq!(
        echo(&operator, host.id(), &ECHO).await.as_deref(),
        Some(&b"ping"[..])
    );

    let forged = SecretKey::from_bytes(&[5; 32]).sign(b"another endpoint");
    let stranger = endpoint(&network, 6, |builder| {
        builder.present(forged, PRESENT.clone())
    })
    .await;
    assert_eq!(echo(&stranger, host.id(), &ECHO).await, None);
    assert!(!admitted.0.lock().expect("the set").contains(&stranger.id()));
    router.shutdown().await.expect("the router stops");
}
