//! The crate's [`Error`].

use std::time::Duration;

use crate::offset::Offset;
use crate::topic::Topic;

/// The result of a `log` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `log` refuses.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The log refused an append or a subscription.
    #[error("log refused request: {reason}")]
    Refused {
        /// The log's reason.
        reason: String,
    },
    /// A conditional append found another newest record than expected; nothing is stored.
    #[error(
        "mismatched newest record: expected {}, found offset {found}",
        expected.map_or_else(|| String::from("none"), |offset| format!("offset {offset}"))
    )]
    Conflict {
        /// The newest record the writer expected, or none for an empty topic.
        expected: Option<Offset>,
        /// The topic's newest record.
        found: Offset,
    },
    /// The log's endpoint refused this one: it is no principal of the locket, or reaches the log
    /// on no protocol ([`net::Error::Refused`]).
    #[error("failed to reach log")]
    Net(#[source] net::Error),
    /// The log did not answer within its bound. An append that ends so may still be stored.
    #[error(
        "no answer from log on topic `{topic}` within {}",
        jiff::fmt::friendly::SpanPrinter::new().unsigned_duration_to_string(.bound)
    )]
    TimedOut {
        /// The topic committed to or folded.
        topic: Topic,
        /// How long the log went without answering.
        bound: Duration,
    },
    /// A table's fold ended, as on a refusal, before it held an entry written to it.
    #[error("fold of topic `{topic}` ended")]
    Ended {
        /// The table's topic.
        topic: Topic,
    },
    /// The text is not a topic.
    #[error(
        "invalid topic `{found}`: expected a path of DNS labels joined by `/`, at most {} bytes",
        crate::MAX_TOPIC
    )]
    Topic {
        /// The text offered.
        found: String,
    },
    /// The store failed. Every append of the failed batch shares the failure, and later appends
    /// fail as fjall's `Poisoned`.
    #[cfg(feature = "server")]
    #[error(transparent)]
    Store(std::sync::Arc<fjall::Error>),
    /// The store holds other than what it writes.
    #[cfg(feature = "server")]
    #[error("expected {expected} in the store, found {found}")]
    Layout {
        /// What the store writes at this place.
        expected: &'static str,
        /// What it holds.
        found: String,
    },
    /// The store's mode does not take the write.
    #[cfg(feature = "server")]
    #[error("store refused write: {reason}")]
    Unwritable {
        /// Why.
        reason: String,
    },
    /// A stored entry fails to decode.
    #[cfg(feature = "server")]
    #[error("failed to decode stored record at offset {offset}")]
    Entry {
        /// The record's offset.
        offset: Offset,
        /// What the decoding refused.
        source: identity::Error,
    },
}

impl Error {
    /// Returns whether the operation may succeed if retried as it is: the log did not answer.
    /// A refusal, a conflict and the store's failures stand.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Error::TimedOut { .. } => true,
            Error::Net(source) => source.is_transient(),
            Error::Refused { .. }
            | Error::Conflict { .. }
            | Error::Ended { .. }
            | Error::Topic { .. } => false,
            #[cfg(feature = "server")]
            Error::Store(_)
            | Error::Layout { .. }
            | Error::Unwritable { .. }
            | Error::Entry { .. } => false,
        }
    }

    /// Returns whether the log answered nothing within its bound: [`Error::TimedOut`].
    #[must_use]
    pub fn is_timeout(&self) -> bool {
        matches!(self, Error::TimedOut { .. })
    }

    /// Returns whether the log refused the request, or its endpoint this one: [`Error::Refused`],
    /// or [`Error::Net`] of [`net::Error::Refused`].
    #[must_use]
    pub fn is_refused(&self) -> bool {
        matches!(
            self,
            Error::Refused { .. } | Error::Net(net::Error::Refused { .. })
        )
    }
}

#[cfg(feature = "server")]
impl From<fjall::Error> for Error {
    fn from(error: fjall::Error) -> Self {
        Error::Store(std::sync::Arc::new(error))
    }
}
