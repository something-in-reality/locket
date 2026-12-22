//! The crate's [`Error`].

use std::io;
use std::sync::Arc;
use std::time::Duration;

use identity::EndpointId;

/// The result of a `net` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// An error returned by a `net` operation.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The endpoint cannot bind its UDP port.
    #[error("failed to bind UDP port {port}")]
    Bind {
        /// The port, or 0 for any port the system picks.
        port: u16,
        /// The cause of the failure.
        #[source]
        source: Box<iroh::endpoint::BindError>,
    },
    /// A connection to a peer failed.
    #[error("failed to connect to `{peer}`")]
    Connect {
        /// The peer.
        peer: EndpointId,
        /// The cause of the failure.
        #[source]
        source: Arc<iroh::endpoint::ConnectError>,
    },
    /// A connection to a peer was not established within the time limit.
    #[error("timed out connecting to `{peer}` after {bound:?}")]
    TimedOut {
        /// The peer.
        peer: EndpointId,
        /// The time limit.
        bound: Duration,
    },
    /// The peer rejected the connection because this endpoint is not one of its members.
    #[error("`{peer}` refused the connection")]
    Refused {
        /// The peer.
        peer: EndpointId,
    },
    /// The peer cannot be reached over the network.
    #[error("`{peer}` is unreachable")]
    Unreachable {
        /// The peer.
        peer: EndpointId,
    },
    /// The connection, or one of its streams, was cut before it ended.
    #[error("connection lost")]
    Cut(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// A frame exceeded [`FRAME`](crate::FRAME) bytes, or a message its limit of streams.
    #[error("exceeded the limit of {limit} bytes or streams")]
    Limit {
        /// The limit.
        limit: usize,
    },
    /// A frame is not the postcard encoding of the value expected.
    #[error("invalid frame")]
    Decode(#[source] postcard::Error),
}

impl schema::Transient for Error {
    /// Returns whether the operation may succeed if retried unchanged: true if the peer was not
    /// reached, if it rejected the connection (its members may change), or if the connection was
    /// cut.
    fn is_transient(&self) -> bool {
        match self {
            Error::Connect { .. }
            | Error::TimedOut { .. }
            | Error::Refused { .. }
            | Error::Unreachable { .. }
            | Error::Cut(_) => true,
            Error::Bind { .. } | Error::Limit { .. } | Error::Decode(_) => false,
        }
    }
}

impl Error {
    /// Returns the error for a connection or stream that was cut by `source`.
    pub(crate) fn cut(source: impl std::error::Error + Send + Sync + 'static) -> Error {
        Error::Cut(Box::new(source))
    }

    /// Returns the error for a stream that ended before what it should have carried.
    pub(crate) fn ended() -> Error {
        Error::cut(io::Error::from(io::ErrorKind::UnexpectedEof))
    }
}
