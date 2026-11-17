//! The crate's error: the log refusing, the log wiped under a reader, a payload that fails to
//! decode, and the store failing beneath the service.

use crate::offset::Offset;

/// The result of a `log` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `log` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The log refused a writer or a subscription: an author outside a topic's writers, or a
    /// topic's name outside the log's bounds.
    #[error("expected the log to accept the request, found it refused: {reason}")]
    Refused {
        /// The log's reason.
        reason: String,
    },
    /// The log answering is another than the one the subscription followed: it was wiped.
    #[error(
        "expected the log the subscription followed, found another; the log was wiped, so read it \
         again from the first offset"
    )]
    Wiped,
    /// A record's payload fails to decode as its topic's type.
    #[error("reading the payload of the record at offset {offset}")]
    Payload {
        /// The record's offset.
        offset: Offset,
        /// What the decoding refused.
        source: identity::Error,
    },
    /// The log answered outside its protocol.
    #[error("expected the log to answer {expected}, found {found}")]
    Protocol {
        /// What the protocol answers at this point.
        expected: &'static str,
        /// What the log answered.
        found: String,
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
