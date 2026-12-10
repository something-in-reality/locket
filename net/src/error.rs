//! The crate's [`Error`].

use std::sync::Arc;
use std::time::Duration;

use identity::EndpointId;

/// The result of a `net` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `net` refuses or fails at.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The endpoint cannot bind its UDP port.
    #[error("failed to bind UDP port {port}")]
    Bind {
        /// The port: 0 for any the system picks.
        port: u16,
        /// What binding failed at.
        #[source]
        source: Box<iroh::endpoint::BindError>,
    },
    /// A connection to a peer failed.
    #[error("failed to connect to `{peer}`")]
    Connect {
        /// The peer.
        peer: EndpointId,
        /// What the connection failed at.
        #[source]
        source: Arc<iroh::endpoint::ConnectError>,
    },
    /// A connection to a peer was not made within its bound.
    #[error("no connection to `{peer}` within {bound:?}")]
    TimedOut {
        /// The peer.
        peer: EndpointId,
        /// The bound.
        bound: Duration,
    },
    /// The network does not reach the peer.
    #[error("`{peer}` is unreachable")]
    Unreachable {
        /// The peer.
        peer: EndpointId,
    },
    /// The connection, or a stream of it, was cut before its end.
    #[error("the connection was cut")]
    Cut(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// A message's bytes, its streams, or a chunk of a stream, are past their limit.
    #[error("past the limit of {limit} bytes or streams")]
    Limit {
        /// The limit.
        limit: usize,
    },
    /// The bytes a peer sent are not a frame of a message.
    #[error("the bytes are no frame")]
    Decode(#[source] postcard::Error),
}

impl Error {
    /// Returns whether the operation may succeed if tried again as it is: the peer was not
    /// reached, or the connection was cut.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Connect { .. }
            | Error::TimedOut { .. }
            | Error::Unreachable { .. }
            | Error::Cut(_) => true,
            Error::Bind { .. } | Error::Limit { .. } | Error::Decode(_) => false,
        }
    }

    /// Returns the error of a connection or a stream cut by `source`.
    pub(crate) fn cut(source: impl std::error::Error + Send + Sync + 'static) -> Error {
        Error::Cut(Box::new(source))
    }
}

impl From<Error> for schema::Error {
    /// Returns `error` as a request's or a stream's: [`schema::Error::Retry`] where it is
    /// transient, and [`schema::Error::Reject`] otherwise, each with the error's report.
    fn from(error: Error) -> schema::Error {
        let report = schema::Report::new(&error).to_string();
        if error.is_transient() {
            schema::Error::Retry(report)
        } else {
            schema::Error::Reject(report)
        }
    }
}
