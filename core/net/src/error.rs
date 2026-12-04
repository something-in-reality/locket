//! The crate's [`Error`].

use std::time::Duration;

use identity::EndpointId;

use crate::Alpn;

/// The result of a `net` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `net` refuses or fails at.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The text is no protocol's name.
    #[error("invalid ALPN `{found}`: expected 1 to 255 bytes of printable ASCII")]
    Alpn {
        /// The text offered.
        found: String,
    },
    /// The endpoint cannot bind.
    #[error("failed to bind endpoint")]
    Bind(#[source] Box<iroh::endpoint::BindError>),
    /// A connection to a peer failed.
    #[error("failed to connect to `{peer}` on `{alpn}`")]
    Connect {
        /// The peer.
        peer: EndpointId,
        /// The protocol.
        alpn: Alpn,
        /// What the connection failed at.
        source: Box<iroh::endpoint::ConnectError>,
    },
    /// A connection to a peer was not made within its bound.
    #[error("no connection to `{peer}` on `{alpn}` within {bound:?}")]
    TimedOut {
        /// The peer.
        peer: EndpointId,
        /// The protocol.
        alpn: Alpn,
        /// The bound.
        bound: Duration,
    },
}
