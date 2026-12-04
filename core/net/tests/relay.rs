//! Endpoints that reach each other through relays in process: by id alone through one relay or
//! whichever of the dialer's relays the peer homes on, the relay routing a key to its newest
//! endpoint; and a host's endpoint on its port.

mod common;

use std::net::{Ipv4Addr, UdpSocket};
use std::time::Duration;

use identity::{RelayUrl, SecretKey};
use iroh::endpoint::{ConnectError, ConnectWithOptsError, ConnectingError, ConnectionClose};
use iroh::endpoint::{ConnectionError, TransportErrorCode, presets};
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh::tls::CaTlsConfig;
use net::{Admit, Alpn, Builder, Endpoint, Loopback, Open};

use common::refused;

/// The ALPN of the test's protocol.
const ECHO: Alpn = Alpn::from_static("test/echo/1");

/// An ALPN no endpoint of the test serves.
const UNSERVED: Alpn = Alpn::from_static("test/unserved/1");

/// TLS's `no_application_protocol` alert (RFC 7301), as QUIC's crypto error code.
const NO_APPLICATION_PROTOCOL: u8 = 120;

/// How long a refusal takes to reach the dialer: QUIC's first round trips through the relay.
const REFUSAL: Duration = Duration::from_secs(5);

/// How long a check waits for what it expects.
const WAIT: Duration = Duration::from_secs(20);

/// Writes one byte on a stream of each connection.
#[derive(Debug, Clone)]
struct Byte;

impl ProtocolHandler for Byte {
    async fn accept(&self, connection: iroh::endpoint::Connection) -> Result<(), AcceptError> {
        let mut send = connection.open_uni().await?;
        send.write_all(b"x").await.map_err(AcceptError::from_err)?;
        send.finish()?;
        connection.closed().await;
        Ok(())
    }
}

/// Refuses every peer.
#[derive(Debug, Clone, Copy)]
struct Closed;

impl Admit for Closed {
    fn admits(&self, _: &identity::EndpointId, _: &Alpn) -> bool {
        false
    }
}

/// Binds the endpoint of key `seed` on `relay`, its fallback relays `fallback` in place of n0's,
/// admitting as `admit` does, and returns it once it holds a home relay.
async fn relayed(
    relay: Option<&RelayUrl>,
    fallback: &[&RelayUrl],
    seed: u8,
    admit: impl Admit,
) -> Endpoint {
    let builder = Builder::new(SecretKey::from_bytes(&[seed; 32]), relay.cloned());
    let network = Loopback::relayed(fallback.iter().copied().cloned());
    let endpoint = builder.loopback(&network).admit(admit).bind().await;
    let endpoint = endpoint.expect("an endpoint");
    tokio::time::timeout(WAIT, endpoint.get_ref().online())
        .await
        .expect("the endpoint connects to a relay");
    endpoint
}

/// Binds the endpoint of key `seed` on `relay` alone, admitting as `admit` does.
async fn endpoint(relay: &RelayUrl, seed: u8, admit: impl Admit) -> Endpoint {
    relayed(Some(relay), &[], seed, admit).await
}

// An endpoint of a locket that declares a relay reaches another by its id alone: the relay
// resolves the id, with no lookup service. An endpoint that knows the relay and has no lookup
// finds no address for the same id.
#[tokio::test]
async fn endpoints_of_one_relay_connect_by_id_alone() {
    let (_, url, _server) = iroh::test_utils::run_relay_server()
        .await
        .expect("a relay server");
    let host = endpoint(&url, 1, Open).await;
    let router = host.router().accept(&ECHO, Byte).spawn();
    let dialer = endpoint(&url, 2, Open).await;
    let connection = tokio::time::timeout(WAIT, dialer.connect(host.id(), &ECHO))
        .await
        .expect("the dial ends")
        .expect("a connection by id alone");
    let mut recv = connection.accept_uni().await.expect("the host's stream");
    assert_eq!(recv.read_to_end(1).await.expect("the byte"), b"x");
    connection.close(0u32.into(), b"done");

    let stranger = iroh::Endpoint::builder(presets::Minimal)
        .relay_mode(iroh::RelayMode::custom([url]))
        .ca_tls_config(CaTlsConfig::insecure_skip_verify())
        .bind()
        .await
        .expect("an endpoint");
    let unresolved = tokio::time::timeout(WAIT, stranger.connect(host.id(), ECHO.as_bytes()))
        .await
        .expect("the dial ends");
    assert!(
        matches!(
            unresolved,
            Err(ConnectError::Connect {
                source: ConnectWithOptsError::NoAddress { .. },
                ..
            })
        ),
        "{unresolved:?}"
    );
    router.shutdown().await.expect("the router stops");
}

// An endpoint reaches a peer by id alone whichever of its relays the peer homes on: the
// locket's, or one of the relays standing for n0's.
#[tokio::test]
async fn an_endpoint_reaches_a_peer_on_any_of_its_relays() {
    let (_, locket, _locket) = iroh::test_utils::run_relay_server()
        .await
        .expect("a relay server");
    let (_, n0, _n0) = iroh::test_utils::run_relay_server()
        .await
        .expect("a relay server");
    let on_locket = relayed(Some(&locket), &[], 1, Open).await;
    let on_n0 = relayed(None, &[&n0], 2, Open).await;
    let routers = [&on_locket, &on_n0].map(|host| host.router().accept(&ECHO, Byte).spawn());
    let dialer = relayed(Some(&locket), &[&n0], 3, Open).await;
    for host in [&on_locket, &on_n0] {
        assert_eq!(byte(&dialer, host, WAIT).await.as_deref(), Some(&b"x"[..]));
    }
    for router in routers {
        router.shutdown().await.expect("the router stops");
    }
}

// Through the relay, a host's refusal reaches the dialer at once: of an ALPN it does not serve,
// as TLS's `no_application_protocol`, the dialer's ClientHello fitting one Initial datagram; and
// of a peer its admit refuses, as `net::Error::Refused` or the connection's close with
// `NOT_ADMITTED`.
#[tokio::test]
async fn an_unserved_or_refused_alpn_reaches_the_dialer_at_once() {
    let (_, url, _server) = iroh::test_utils::run_relay_server()
        .await
        .expect("a relay server");
    let open = endpoint(&url, 1, Open).await;
    let closed = endpoint(&url, 2, Closed).await;
    let routers = [&open, &closed].map(|host| host.router().accept(&ECHO, Byte).spawn());
    let dialer = endpoint(&url, 3, Open).await;

    let unserved = tokio::time::timeout(REFUSAL, dialer.connect(open.id(), &UNSERVED))
        .await
        .expect("the refusal arrives within the first round trips")
        .expect_err("the host serves no such ALPN");
    let code = TransportErrorCode::crypto(NO_APPLICATION_PROTOCOL);
    assert!(
        matches!(
            &unserved,
            net::Error::Connect { source, .. } if matches!(
                &**source,
                ConnectError::Connecting {
                    source: ConnectingError::ConnectionError {
                        source: ConnectionError::ConnectionClosed(ConnectionClose { error_code, .. }),
                        ..
                    },
                    ..
                } if *error_code == code
            )
        ),
        "{unserved:?}"
    );

    let refusal = tokio::time::timeout(REFUSAL, refused(&dialer, closed.id(), &ECHO))
        .await
        .expect("the refusal arrives within the first round trips");
    assert!(refusal);
    for router in routers {
        router.shutdown().await.expect("the router stops");
    }
}

/// Returns the byte `dialer` reads from `host` on [`ECHO`], within `bound`.
async fn byte(dialer: &Endpoint, host: &Endpoint, bound: Duration) -> Option<Vec<u8>> {
    let read = async {
        let connection = dialer.connect(host.id(), &ECHO).await.ok()?;
        let mut recv = connection.accept_uni().await.ok()?;
        recv.read_to_end(1).await.ok()
    };
    tokio::time::timeout(bound, read).await.ok().flatten()
}

// A relay routes an endpoint id to its newest connection alone: of two endpoints bound at once
// under one key, the newer reaches a host through the relay and the older no longer does. So one
// key is one process, and an operator, of which a person runs any number at once, binds a key of
// its own and presents the locket's signature (`Builder::present`).
#[tokio::test]
async fn a_relay_reaches_only_the_newest_endpoint_of_a_key() {
    let (_, url, _server) = iroh::test_utils::run_relay_server()
        .await
        .expect("a relay server");
    let host = endpoint(&url, 1, Open).await;
    let router = host.router().accept(&ECHO, Byte).spawn();
    let older = endpoint(&url, 2, Open).await;
    assert_eq!(byte(&older, &host, WAIT).await.as_deref(), Some(&b"x"[..]));
    let newer = endpoint(&url, 2, Open).await;
    assert_eq!(byte(&newer, &host, WAIT).await.as_deref(), Some(&b"x"[..]));
    assert_eq!(byte(&older, &host, REFUSAL).await, None);
    router.shutdown().await.expect("the router stops");
}

// A host's endpoint binds its port, and fails with `Error::Bind` of the port while another socket
// holds it. If another program on this machine holds the port, only the refusal is checked.
#[tokio::test]
async fn a_host_binds_the_port_and_fails_to_while_another_socket_holds_it() {
    let relay: RelayUrl = "https://relay.invalid".parse().expect("a relay URL");
    let builder = || Builder::new(SecretKey::from_bytes(&[1; 32]), Some(relay.clone()));
    let taken = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, net::PORT));
    let refused = builder()
        .port(net::PORT)
        .bind()
        .await
        .expect_err("the port taken");
    assert!(
        matches!(
            refused,
            net::Error::Bind {
                port: net::PORT,
                ..
            }
        ),
        "{refused:?}"
    );
    let Ok(taken) = taken else {
        return;
    };
    drop(taken);
    let host = builder().port(net::PORT).bind().await.expect("a host");
    let sockets = host.get_ref().bound_sockets();
    let v4 = sockets.iter().find(|socket| socket.is_ipv4());
    assert_eq!(v4.expect("an IPv4 socket").port(), net::PORT);
    host.close().await;
}
