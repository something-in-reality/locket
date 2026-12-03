//! The crate's [`Error`].

use std::borrow::Cow;
use std::time::Duration;

use crate::offset::Offset;

/// The result of a `log` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `log` refuses.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The log refused an append or a subscription.
    #[error("the log refused the request: {reason}")]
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
    /// The log did not answer within its bound. An append that ends so may still be stored.
    #[error(
        "no answer from the log on topic `{topic}` within {}",
        jiff::fmt::friendly::SpanPrinter::new().unsigned_duration_to_string(.bound)
    )]
    TimedOut {
        /// The topic committed to or folded.
        topic: Cow<'static, str>,
        /// How long the log went without answering.
        bound: Duration,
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
    #[error("the store refuses the write: {reason}")]
    Unwritable {
        /// Why.
        reason: String,
    },
    /// A stored entry fails to decode.
    #[cfg(feature = "server")]
    #[error("failed to decode the stored record at offset {offset}")]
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
            Error::Refused { .. } | Error::Conflict { .. } => false,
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

    /// Returns whether the log refused the request: [`Error::Refused`].
    #[must_use]
    pub fn is_refused(&self) -> bool {
        matches!(self, Error::Refused { .. })
    }
}

#[cfg(feature = "server")]
impl From<fjall::Error> for Error {
    fn from(error: fjall::Error) -> Self {
        Error::Store(std::sync::Arc::new(error))
    }
}
