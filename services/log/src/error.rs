//! The crate's one refusal: the broker, the records it carries, and the fold
//! that reads them.

use iggy::prelude::IggyError;

/// The result of a `belmont-log` verb.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `belmont-log` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The broker refused, or did not answer inside the exchange deadline.
    #[error(transparent)]
    Broker(#[from] IggyError),
    /// The log does not carry what a read expected of it.
    ///
    /// A record under a content type its topic does not carry, an append with
    /// no record behind it, a tail that stopped arriving.
    #[error("{0}")]
    Record(String),
    /// A record's payload is not the message its content type names.
    #[error(transparent)]
    Decode(#[from] prost::DecodeError),
    /// A record's payload decoded, and carries a field this belmont does not
    /// read.
    #[error(transparent)]
    Protocol(#[from] protocol::Error),
    /// A fold no read can run.
    #[error("{0}")]
    Fold(String),
    /// The broker's socket did not answer.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// A stream accepted on the mesh opened and said nothing.
    ///
    /// Reading the client's opening command is what spends a broker session,
    /// so a stream that never sends one is dropped holding none.
    #[error("expected a command on an accepted stream within {after:?}, found none")]
    Silent {
        /// How long the stream was held open in silence.
        after: std::time::Duration,
    },
    /// The environment does not name the broker's account.
    #[error("expected ${name} in the environment, found none")]
    Env {
        /// The variable the broker's unit writes.
        name: &'static str,
    },
    /// This host's clock does not read as microseconds since the epoch.
    #[error("expected a clock reading inside the microsecond epoch, found {found:?}")]
    Clock {
        /// What the clock read.
        found: std::time::SystemTime,
    },
    /// The broker holds a topic under a configuration other than the one
    /// this belmont creates.
    ///
    /// Retention is the one that breaks the cluster: expiring `path-info` and
    /// not `event` turns the object sweep permanently off, and expiring
    /// `event` and not `path-info` collects every blob past its grace window.
    #[error("expected `{topic}` with {expected}, found {found}")]
    Topic {
        /// The topic the broker answered for.
        topic: protocol::Topic,
        /// The configuration a topic is created with.
        expected: String,
        /// The configuration the broker holds this one under.
        found: String,
    },
    /// The broker refused the front's login.
    #[error("expected the broker to accept the login, found status {status}")]
    Login {
        /// The status the broker answered with.
        status: u32,
    },
}

impl Error {
    /// Returns the refusal `statement` is, in [`Error::Record`].
    pub(crate) fn record(statement: impl Into<String>) -> Self {
        Error::Record(statement.into())
    }

    /// Returns the refusal `statement` is, in [`Error::Fold`].
    pub(crate) fn fold(statement: impl Into<String>) -> Self {
        Error::Fold(statement.into())
    }
}
