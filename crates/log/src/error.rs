//! The crate's error: the log refusing, the log failing to answer, and the store failing beneath
//! the server.

use std::time::Duration;

use crate::offset::Offset;

/// The result of a `log` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `log` refuses.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The log refused an append or a subscription: an author outside a topic's writers, or a
    /// topic's name outside the log's bounds.
    #[error("the log refused the request: {reason}")]
    Refused {
        /// The log's reason.
        reason: String,
    },
    /// The log stored nothing: the writer is conditional, and the topic's newest record is
    /// another than the one it expects.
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
    /// The log answered nothing within the bound: its host is unreachable, or its store has
    /// stopped writing. The log may hold an append that ends so.
    #[error(
        "the log timed out after {}",
        jiff::fmt::friendly::SpanPrinter::new().unsigned_duration_to_string(.bound)
    )]
    TimedOut {
        /// The topic appended to or folded.
        topic: &'static str,
        /// How long the log went without answering.
        bound: Duration,
    },
    /// The store failed. Every append of a batch that fails to store shares the failure, and
    /// every later append fails as fjall's `Poisoned`.
    #[cfg(feature = "server")]
    #[error(transparent)]
    Store(std::sync::Arc<fjall::Error>),
    /// The store departs from the layout it writes: a key other than an offset, or a malformed
    /// id.
    #[cfg(feature = "server")]
    #[error("expected {expected} in the store, found {found}")]
    Layout {
        /// What the store writes at this place.
        expected: &'static str,
        /// What it holds.
        found: String,
    },
    /// The store refuses a write in its mode: an append to a replica or to a log that has ended
    /// on it, a leader's record out of order or into a store that is no replica, or a change of
    /// mode its mode does not take.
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
