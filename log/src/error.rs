//! The crate's [`Error`], and [`Failure`], an error as it crosses between hosts.

use std::io;

use serde::{Deserialize, Serialize};

use crate::event::Offset;

/// The result of a `log` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Why the log did not do what it was asked.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A conditional event found its key's newest event otherwise; nothing of its batch is
    /// appended.
    #[error(
        "put {index} found its key's newest event at {}",
        newest.map_or_else(|| String::from("none"), |offset| format!("offset {offset}"))
    )]
    Conflict {
        /// The put whose condition failed, by its place in the batch.
        index: usize,
        /// The offset of the key's newest event, or `None` where the key holds none.
        newest: Option<Offset>,
    },
    /// The log refused the request: its author does not append to or read the topic, or the
    /// request is malformed.
    #[error("log refused request: {reason}")]
    Refused {
        /// The log's reason.
        reason: String,
    },
    /// No store that leads answered in time. An append that ends so may still be appended.
    #[error("log unavailable: {reason}")]
    Unavailable {
        /// What was missing.
        reason: String,
    },
    /// An event's value is not postcard of the type it is read as.
    #[error("event undecodable")]
    Undecodable(#[source] schema::Error),
    /// A store failed.
    #[error("log store failed")]
    Store(#[source] io::Error),
    /// The answer of a store is not the log's encoding.
    #[error("failed to decode log's answer")]
    Wire(#[source] postcard::Error),
}

impl Error {
    /// Returns whether the operation may succeed if retried as it is: no store that leads
    /// answered. A conflict, a refusal and a store's failure stand.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        matches!(self, Error::Unavailable { .. })
    }
}

impl From<fjall::Error> for Error {
    fn from(error: fjall::Error) -> Self {
        Error::Store(io::Error::other(error))
    }
}

impl From<Error> for schema::Error {
    /// Returns `error` as the contract's: [`schema::Error::Retry`] where it is transient, and
    /// [`schema::Error::Reject`] otherwise, its chain as text.
    fn from(error: Error) -> Self {
        let text = schema::Report::new(&error).to_string();
        if error.is_transient() {
            schema::Error::Retry(text)
        } else {
            schema::Error::Reject(text)
        }
    }
}

/// An error as a store answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Failure {
    /// As [`Error::Conflict`].
    Conflict {
        /// The put whose condition failed.
        index: usize,
        /// The offset of the key's newest event.
        newest: Option<Offset>,
    },
    /// As [`Error::Refused`].
    Refused(String),
    /// As [`Error::Unavailable`].
    Unavailable(String),
    /// A store that knows no leader, and did nothing of what it was asked: another store host
    /// may lead. As [`Error::Unavailable`] where none does.
    Leaderless(String),
    /// As [`Error::Store`], with the failure's chain as text.
    Store(String),
}

impl Failure {
    /// Returns the failure of a store that failed with `error`, its chain as text.
    pub(crate) fn store(error: &(dyn std::error::Error + 'static)) -> Failure {
        Failure::Store(schema::Report::new(error).to_string())
    }
}

impl From<fjall::Error> for Failure {
    fn from(error: fjall::Error) -> Self {
        Failure::store(&error)
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Failure::store(&error)
    }
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Conflict { index, newest } => Error::Conflict { index, newest },
            Failure::Refused(reason) => Error::Refused { reason },
            Failure::Unavailable(reason) | Failure::Leaderless(reason) => {
                Error::Unavailable { reason }
            }
            Failure::Store(reason) => Error::Store(io::Error::other(reason)),
        }
    }
}
