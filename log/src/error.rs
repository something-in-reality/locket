//! The crate's [`Error`], and [`Failure`], an error as it crosses between hosts.

use std::io;

use schema::declaration::Mode;
use schema::{Principal, TopicName, Transient};
use serde::{Deserialize, Serialize};

/// The result of a `log` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Why the log did not do what it was asked.
#[derive(Debug, thiserror::Error)]
pub enum Error {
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
    /// The author is granted to write the topic, and may not write the key: the topic's event
    /// binds the key to another host.
    #[error("{author} may not write `{key}` of `{topic}`")]
    KeyDenied {
        /// Who asked.
        author: Principal,
        /// The topic.
        topic: TopicName,
        /// The key.
        key: String,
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
    /// Returns the error of a log that did not answer for `reason`.
    pub(crate) fn unavailable(reason: impl Into<String>) -> Error {
        Error::Unavailable(reason.into().into())
    }
}

impl Transient for Error {
    /// Returns whether the operation may succeed if retried as it is: no log host that leads
    /// answered. A refusal and a store's failure stand.
    fn is_transient(&self) -> bool {
        matches!(self, Error::Unavailable(_))
    }
}

impl From<fjall::Error> for Error {
    fn from(error: fjall::Error) -> Self {
        Error::Store(io::Error::other(error))
    }
}

impl From<schema::log::Error> for Error {
    /// Returns what the typed topic refused: a value that is not its type as
    /// [`Error::Decode`], and anything else as [`Error::Rejected`].
    fn from(error: schema::log::Error) -> Self {
        match error {
            schema::log::Error::Decode(error) => Error::Decode(error),
            error => Error::Rejected(error.to_string()),
        }
    }
}

/// An error as a log host answers it; each text is that host's report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Failure {
    /// As [`Error::PermissionDenied`].
    PermissionDenied {
        /// Who asked.
        author: Principal,
        /// The topic.
        topic: TopicName,
        /// How it asked to reach it.
        how: Mode,
    },
    /// As [`Error::KeyDenied`].
    KeyDenied {
        /// Who asked.
        author: Principal,
        /// The topic.
        topic: TopicName,
        /// The key.
        key: String,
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
            Failure::PermissionDenied { author, topic, how } => {
                Error::PermissionDenied { author, topic, how }
            }
            Failure::KeyDenied { author, topic, key } => Error::KeyDenied { author, topic, key },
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
            Error::PermissionDenied {
                author: Principal::Operator,
                topic,
                how: Mode::Write,
            },
            Error::unavailable("no log host answered"),
            Error::Rejected(String::from("refused")),
            Error::Decode(postcard::Error::DeserializeBadEncoding),
            Error::Store(io::Error::other("failed")),
        ];
        let transient = errors.map(|error| error.is_transient());
        assert_eq!(transient, [false, true, false, false, false]);
    }
}
