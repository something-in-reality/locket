//! The relay preset in process: two endpoints that share one relay server and no lookup service,
//! and a host's refusal of an ALPN it does not serve.

use std::time::Duration;

use iroh::endpoint::{
    ConnectError, ConnectingError, ConnectionClose, ConnectionError, TransportErrorCode, presets,
};
use iroh::tls::CaTlsConfig;
use iroh::{Endpoint, RelayMode};
use protocol::Relay;

/// The ALPN of the test's protocol.
const ECHO: &[u8] = b"locket-test/echo/0";

/// An ALPN no endpoint of the test serves.
const UNSERVED: &[u8] = b"locket-test/unserved/0";

/// TLS's `no_application_protocol` alert (RFC 7301), as QUIC's crypto error code.
const NO_APPLICATION_PROTOCOL: u8 = 120;

/// How long a refusal takes to reach the dialer: QUIC's first round trips.
const REFUSAL: Duration = Duration::from_secs(5);

/// How long a check waits for what it expects.
const WAIT: Duration = Duration::from_secs(20);

/// Binds an endpoint that accepts [`ECHO`], with `preset`, trusting the test relay's self-signed
/// certificate.
async fn endpoint(preset: impl presets::Preset) -> Endpoint {
    Endpoint::builder(preset)
        .ca_tls_config(CaTlsConfig::insecure_skip_verify())
        .alpns(vec![ECHO.to_vec()])
        .bind()
        .await
        .expect("an endpoint")
}

// An endpoint of a locket that declares a relay reaches another by its id alone: the preset
// resolves the id to the relay, with no lookup service. An endpoint that knows the relay and has
// no lookup finds no address for the same id.
#[tokio::test]
async fn endpoints_of_one_relay_connect_by_id_alone() {
    let (_, url, _server) = iroh::test_utils::run_relay_server()
        .await
        .expect("a relay server");
    let relay = Relay::from(Some(url.clone()));
    let (dialer, host) = (endpoint(relay.clone()).await, endpoint(relay).await);
    tokio::time::timeout(WAIT, host.online())
        .await
        .expect("the host connects to its relay");

    let served = host.clone();
    let serving = tokio::spawn(async move {
        let connection = served.accept().await.expect("an incoming connection");
        let connection = connection.await.expect("the handshake");
        let mut send = connection.open_uni().await.expect("a stream");
        send.write_all(b"x").await.expect("a byte");
        send.finish().expect("the stream's end");
        connection.closed().await;
    });
    let connection = tokio::time::timeout(WAIT, dialer.connect(host.id(), ECHO))
        .await
        .expect("the dial ends")
        .expect("a connection by id alone");
    let mut recv = connection.accept_uni().await.expect("the host's stream");
    assert_eq!(recv.read_to_end(1).await.expect("the byte"), b"x");
    connection.close(0u32.into(), b"done");
    serving.await.expect("the host's task");

    let without = presets::Minimal;
    let stranger = Endpoint::builder(without)
        .relay_mode(RelayMode::custom([url]))
        .ca_tls_config(CaTlsConfig::insecure_skip_verify())
        .bind()
        .await
        .expect("an endpoint");
    let refused = tokio::time::timeout(WAIT, stranger.connect(host.id(), ECHO))
        .await
        .expect("the dial ends");
    assert!(
        refused.is_err(),
        "expected no address for an id without the preset's lookup"
    );
}

// A host's refusal of an ALPN it does not serve reaches the dialer at once, as TLS's
// `no_application_protocol`: the dialer's ClientHello fits one Initial datagram, so the host
// answers the failed handshake.
#[tokio::test]
async fn a_refused_alpn_reaches_the_dialer_at_once() {
    let (_, url, _server) = iroh::test_utils::run_relay_server()
        .await
        .expect("a relay server");
    let relay = Relay::from(Some(url));
    let (dialer, host) = (endpoint(relay.clone()).await, endpoint(relay).await);
    tokio::time::timeout(WAIT, host.online())
        .await
        .expect("the host connects to its relay");
    let served = host.clone();
    let serving = tokio::spawn(async move {
        while let Some(incoming) = served.accept().await {
            // A refused handshake fails here; the dialer is the one that observes it.
            let _ = incoming.await;
        }
    });

    let refused = tokio::time::timeout(REFUSAL, dialer.connect(host.id(), UNSERVED))
        .await
        .expect("the refusal arrives within the first round trips")
        .expect_err("the host serves no such ALPN");
    let code = TransportErrorCode::crypto(NO_APPLICATION_PROTOCOL);
    assert!(
        matches!(
            &refused,
            ConnectError::Connecting {
                source: ConnectingError::ConnectionError {
                    source: ConnectionError::ConnectionClosed(ConnectionClose { error_code, .. }),
                    ..
                },
                ..
            } if *error_code == code
        ),
        "{refused:?}"
    );
    serving.abort();
}
