//! The crate's [`Error`], and [`Failure`], an error as it crosses between hosts.

use std::io;

use schema::declaration::Mode;
use schema::{Principal, TopicName};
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
    /// The author is not granted to reach the topic so.
    #[error("{author} may not {how} `{topic}`")]
    PermissionDenied {
        /// Who asked.
        author: Principal,
        /// The topic.
        topic: TopicName,
        /// How it asked to reach it.
        how: Mode,
    },
    /// No log host that leads answered in time. An append that ends so may still be appended.
    #[error("log unavailable")]
    Unavailable(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// A log host refused the request for good: its report.
    #[error("log host rejected the request: {0}")]
    Rejected(String),
    /// An event's value, or a log host's answer, is not postcard of the type it is read as.
    #[error("undecodable")]
    Decode(#[source] postcard::Error),
    /// A store failed.
    #[error("log store failed")]
    Store(#[source] io::Error),
}

impl Error {
    /// Returns whether the operation may succeed if retried as it is: no log host that leads
    /// answered. A conflict, a refusal and a store's failure stand.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        matches!(self, Error::Unavailable(_))
    }

    /// Returns the error of a log that did not answer for `reason`.
    pub(crate) fn unavailable(reason: impl Into<String>) -> Error {
        Error::Unavailable(reason.into().into())
    }
}

impl From<fjall::Error> for Error {
    fn from(error: fjall::Error) -> Self {
        Error::Store(io::Error::other(error))
    }
}

impl From<Error> for schema::Error {
    /// Returns `error` as a request answers it.
    fn from(error: Error) -> Self {
        schema::Error::of(&error, error.is_transient())
    }
}

/// An error as a log host answers it; each text is that host's report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Failure {
    /// As [`Error::Conflict`].
    Conflict {
        /// The put whose condition failed.
        index: usize,
        /// The offset of the key's newest event.
        newest: Option<Offset>,
    },
    /// As [`Error::PermissionDenied`].
    PermissionDenied {
        /// Who asked.
        author: Principal,
        /// The topic.
        topic: TopicName,
        /// How it asked to reach it.
        how: Mode,
    },
    /// As [`Error::Rejected`].
    Rejected(String),
    /// As [`Error::Unavailable`].
    Unavailable(String),
    /// A store that knows no leader, and did nothing of what it was asked: another log host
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
            Failure::PermissionDenied { author, topic, how } => {
                Error::PermissionDenied { author, topic, how }
            }
            Failure::Rejected(reason) => Error::Rejected(reason),
            Failure::Unavailable(reason) | Failure::Leaderless(reason) => {
                Error::unavailable(reason)
            }
            Failure::Store(reason) => Error::Store(io::Error::other(reason)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unanswered_log_is_transient() {
        let topic = TopicName::from_static("test:notes@1");
        let errors = [
            Error::Conflict {
                index: 0,
                newest: None,
            },
            Error::PermissionDenied {
                author: Principal::Anonymous,
                topic,
                how: Mode::Write,
            },
            Error::unavailable("no log host answered"),
            Error::Rejected(String::from("refused")),
            Error::Decode(postcard::Error::DeserializeBadEncoding),
            Error::Store(io::Error::other("failed")),
        ];
        let transient = errors.map(|error| error.is_transient());
        assert_eq!(transient, [false, false, true, false, false, false]);
    }
}
