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
    #[error("failed to bind UDP port {port}")]
    Bind {
        /// 0 for any port the system picks.
        port: u16,
        #[source]
        source: Box<iroh::endpoint::BindError>,
    },
    #[error("failed to connect")]
    Connect {
        peer: EndpointId,
        #[source]
        source: Arc<iroh::endpoint::ConnectError>,
    },
    #[error("timed out connecting after {bound:?}")]
    TimedOut {
        peer: EndpointId,
        bound: Duration,
    },
    /// This endpoint is not one of the peer's members.
    #[error("connection refused")]
    Refused {
        peer: EndpointId,
    },
    #[error("unreachable")]
    Unreachable {
        peer: EndpointId,
    },
    #[error("connection lost")]
    Cut(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// A frame exceeded [`FRAME`](crate::FRAME) bytes, or a message its limit of streams.
    #[error("exceeded the limit of {limit} bytes or streams")]
    Limit {
        limit: usize,
    },
    #[error("invalid frame")]
    Decode(#[source] postcard::Error),
}

impl schema::Transient for Error {
    /// A peer that refuses may change its members.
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
    pub(crate) fn cut(source: impl std::error::Error + Send + Sync + 'static) -> Error {
        Error::Cut(Box::new(source))
    }

    pub(crate) fn ended() -> Error {
        Error::cut(io::Error::from(io::ErrorKind::UnexpectedEof))
    }
}
