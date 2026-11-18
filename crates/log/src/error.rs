//! The crate's error: the log refusing, a payload that fails to decode, and the store failing
//! beneath the service.

use crate::offset::Offset;

/// The result of a `log` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `log` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The log refused an append or a subscription: an author outside a topic's writers, or a
    /// topic's name outside the log's bounds.
    #[error("expected the log to accept the request, found it refused: {reason}")]
    Refused {
        /// The log's reason.
        reason: String,
    },
    /// The log stored nothing: the writer is conditional, and the topic's newest record is
    /// another than the one it expects.
    #[error(
        "expected the topic's newest record {}, found one at offset {found}",
        expected.map_or_else(|| String::from("to be none"), |offset| format!("at offset {offset}"))
    )]
    Conflict {
        /// The newest record the writer expected, or none for an empty topic.
        expected: Option<Offset>,
        /// The topic's newest record.
        found: Offset,
    },
    /// A record's payload fails to decode as its topic's type.
    #[error("reading the payload of the record at offset {offset}")]
    Payload {
        /// The record's offset.
        offset: Offset,
        /// What the decoding refused.
        source: identity::Error,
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
    /// A stored entry fails to decode.
    #[cfg(feature = "server")]
    #[error("reading the stored record at offset {offset}")]
    Entry {
        /// The record's offset.
        offset: Offset,
        /// What the decoding refused.
        source: identity::Error,
    },
}

#[cfg(feature = "server")]
impl From<fjall::Error> for Error {
    fn from(error: fjall::Error) -> Self {
        Error::Store(std::sync::Arc::new(error))
    }
}
