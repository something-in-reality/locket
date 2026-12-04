//! What the loopback and relay tests share: the refusal of a connection.

use identity::EndpointId;
use iroh::endpoint::ConnectionError;
use net::{Alpn, Endpoint};

/// Returns whether `endpoint`'s connection to `peer` on `alpn` is refused: by [`Endpoint::connect`],
/// or by the close of the connection it returns.
pub(crate) async fn refused(endpoint: &Endpoint, peer: EndpointId, alpn: &Alpn) -> bool {
    match endpoint.connect(peer, alpn).await {
        Err(net::Error::Refused { peer: by, alpn: on }) => by == peer && on == *alpn,
        Err(_) => false,
        Ok(connection) => matches!(
            connection.closed().await,
            ConnectionError::ApplicationClosed(close) if close.error_code == net::NOT_ADMITTED
        ),
    }
}
