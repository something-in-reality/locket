//! The crate's [`Error`], and [`Failure`], the form of an error sent between hosts.

use std::io;

use schema::declaration::Mode;
use schema::{Principal, TopicName, Transient};
use serde::{Deserialize, Serialize};

/// The result of a `log` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// An error returned by a `log` operation.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The author has no grant for this access to the topic.
    #[error("permission denied: {author} cannot {how} `{topic}`")]
    PermissionDenied {
        /// The author of the request.
        author: Principal,
        /// The topic.
        topic: TopicName,
        /// The requested access.
        how: Mode,
    },
    /// The author has a grant to write the topic but may not write the key, because the topic's
    /// event binds the key to another host.
    #[error("permission denied: {author} cannot write key `{key}` of `{topic}`")]
    KeyDenied {
        /// The author of the request.
        author: Principal,
        /// The topic.
        topic: TopicName,
        /// The key.
        key: String,
    },
    /// The leader rejected the request under a declaration older than the one this host has, and
    /// may admit it once it applies this host's declaration.
    #[error("rejected by a leader whose declaration is older than serial {held}")]
    Stale {
        /// The serial of the declaration the leader checked against; `None` if it had none.
        judged: Option<u64>,
        /// The serial of the declaration this host has.
        held: u64,
        /// The leader's rejection.
        #[source]
        refusal: Box<Error>,
    },
    /// No leading log host responded in time. An append that fails this way may still be
    /// appended.
    #[error("log unavailable")]
    Unavailable(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// A log host rejected the request permanently; contains the host's report.
    #[error("log host rejected the request: {0}")]
    Rejected(String),
    /// An event's value, or a log host's response, is not the postcard encoding of the type it is
    /// read as.
    #[error("failed to decode")]
    Decode(#[source] postcard::Error),
    /// A store failed.
    #[error("log store error")]
    Store(#[source] io::Error),
}

impl Error {
    /// Returns the error for a log that did not respond, with `reason`.
    pub(crate) fn unavailable(reason: impl Into<String>) -> Error {
        Error::Unavailable(reason.into().into())
    }
}

impl Transient for Error {
    /// Returns whether the operation may succeed if retried unchanged: no leading log host
    /// responded, or the leader checked it against an older declaration than this host's. Any
    /// other rejection, and a store's failure, are permanent.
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
    /// Converts an error from a typed topic: a value that is not of the topic's type becomes
    /// [`Error::Decode`], and any other error becomes [`Error::Rejected`].
    fn from(error: schema::log::Error) -> Self {
        match error {
            schema::log::Error::Decode(error) => Error::Decode(error),
            error => Error::Rejected(error.to_string()),
        }
    }
}

/// An error as a log host sends it; each string is that host's report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Failure {
    /// Like [`Error::PermissionDenied`], under the declaration with serial `serial`.
    PermissionDenied {
        /// The author of the request.
        author: Principal,
        /// The topic.
        topic: TopicName,
        /// The requested access.
        how: Mode,
        /// The serial of the declaration the leader checked against; `None` if it had none.
        serial: Option<u64>,
    },
    /// Like [`Error::KeyDenied`], under the declaration with serial `serial`.
    KeyDenied {
        /// The author of the request.
        author: Principal,
        /// The topic.
        topic: TopicName,
        /// The key.
        key: String,
        /// The serial of the declaration the leader checked against; `None` if it had none.
        serial: Option<u64>,
    },
    /// Like [`Error::Rejected`].
    Rejected(String),
    /// Like [`Error::Unavailable`].
    Unavailable(String),
    /// The store knows no leader and performed none of the request; another log host may be the
    /// leader. Read as [`Error::Unavailable`] if none is.
    Leaderless(String),
    /// Like [`Error::Store`], with the failure's error chain as text.
    Store(String),
}

impl Failure {
    /// Returns the failure for a store that failed with `error`, with its error chain as text.
    pub(crate) fn store(error: &(dyn std::error::Error + 'static)) -> Failure {
        Failure::Store(schema::Report::new(error).to_string())
    }

    /// Returns the failure as an [`Error`] for a host that has the declaration with serial `held`.
    /// A rejection the leader made under an older declaration, or under none, becomes
    /// [`Error::Stale`]; any other failure becomes the corresponding error.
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
