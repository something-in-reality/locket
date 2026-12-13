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
    #[error("permission denied: {author} cannot {how} `{topic}`")]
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
    #[error("permission denied: {author} cannot write key `{key}` of `{topic}`")]
    KeyDenied {
        /// Who asked.
        author: Principal,
        /// The topic.
        topic: TopicName,
        /// The key.
        key: String,
    },
    /// The leader refused the request by a declaration older than the one this host holds, and
    /// may admit it once it applies this host's.
    #[error("rejected by a leader whose declaration is older than serial {held}")]
    Stale {
        /// The serial of the declaration the leader judged by; `None` where it held none.
        judged: Option<u64>,
        /// The serial of the declaration this host holds.
        held: u64,
        /// The leader's refusal.
        #[source]
        refusal: Box<Error>,
    },
    /// No log host that leads answered in time. An append that ends so may still be appended.
    #[error("log unavailable")]
    Unavailable(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// A log host refused the request for good: its report.
    #[error("log host rejected the request: {0}")]
    Rejected(String),
    /// An event's value, or a log host's answer, is not postcard of the type it is read as.
    #[error("failed to decode")]
    Decode(#[source] postcard::Error),
    /// A store failed.
    #[error("log store error")]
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
    /// answered, or the leader judged it by an older declaration than this host's. Any other
    /// refusal and a store's failure stand.
    fn is_transient(&self) -> bool {
        matches!(self, Error::Unavailable(_) | Error::Stale { .. })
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
    /// As [`Error::PermissionDenied`], by the declaration of serial `serial`.
    PermissionDenied {
        /// Who asked.
        author: Principal,
        /// The topic.
        topic: TopicName,
        /// How it asked to reach it.
        how: Mode,
        /// The serial of the declaration the leader judged by; `None` where it held none.
        serial: Option<u64>,
    },
    /// As [`Error::KeyDenied`], by the declaration of serial `serial`.
    KeyDenied {
        /// Who asked.
        author: Principal,
        /// The topic.
        topic: TopicName,
        /// The key.
        key: String,
        /// The serial of the declaration the leader judged by; `None` where it held none.
        serial: Option<u64>,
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

    /// Returns the failure as a host that holds the declaration of serial `held` reads it: a
    /// refusal the leader judged by an older declaration, or by none, as [`Error::Stale`]; any
    /// other as the error it is.
    pub(crate) fn read(self, held: Option<u64>) -> Error {
        let (error, judged) = match self {
            Failure::PermissionDenied {
                author,
                topic,
                how,
                serial,
            } => (Error::PermissionDenied { author, topic, how }, serial),
            Failure::KeyDenied {
                author,
                topic,
                key,
                serial,
            } => (Error::KeyDenied { author, topic, key }, serial),
            Failure::Rejected(reason) => return Error::Rejected(reason),
            Failure::Unavailable(reason) | Failure::Leaderless(reason) => {
                return Error::unavailable(reason);
            }
            Failure::Store(reason) => return Error::Store(io::Error::other(reason)),
        };
        match held {
            Some(held) if judged < Some(held) => Error::Stale {
                judged,
                held,
                refusal: Box::new(error),
            },
            _ => error,
        }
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

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;

    #[test]
    fn a_refusal_by_an_older_declaration_than_the_hosts_is_stale_and_any_other_stands() {
        let refusal = |serial| Failure::KeyDenied {
            author: Principal::Operator,
            topic: TopicName::from_static("test:notes@1"),
            key: String::from("a"),
            serial,
        };
        let read = [
            (None, None),
            (Some(2), None),
            (None, Some(2)),
            (Some(1), Some(2)),
            (Some(2), Some(2)),
            (Some(3), Some(2)),
        ]
        .map(|(judged, held)| match refusal(judged).read(held) {
            Error::Stale {
                judged,
                held,
                refusal,
            } if matches!(*refusal, Error::KeyDenied { .. }) => Some((judged, held)),
            Error::KeyDenied { .. } => None,
            error => panic!("a refusal: {error}"),
        });
        let stale = [None, None, Some((None, 2)), Some((Some(1), 2)), None, None];
        assert_eq!(read, stale);
        let granted = Failure::PermissionDenied {
            author: Principal::Operator,
            topic: TopicName::from_static("test:notes@1"),
            how: Mode::Read,
            serial: Some(1),
        };
        assert_matches!(granted.read(Some(2)), Error::Stale { .. });
    }

    #[test]
    fn an_unanswered_log_and_a_stale_refusal_alone_are_transient() {
        let denied = || Error::PermissionDenied {
            author: Principal::Operator,
            topic: TopicName::from_static("test:notes@1"),
            how: Mode::Write,
        };
        let errors = [
            denied(),
            Error::Stale {
                judged: Some(1),
                held: 2,
                refusal: Box::new(denied()),
            },
            Error::unavailable("no log host answered"),
            Error::Rejected(String::from("refused")),
            Error::Decode(postcard::Error::DeserializeBadEncoding),
            Error::Store(io::Error::other("failed")),
        ];
        let transient = errors.map(|error| error.is_transient());
        assert_eq!(transient, [false, true, true, false, false, false]);
    }
}
