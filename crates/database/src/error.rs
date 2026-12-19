//! [`Error`]: why the database did not perform an operation.

use std::io;

use schema::database::{Hash, Offset};
use schema::declaration::Mode;
use schema::{Name, Principal, TopicName, Transient};

use crate::admit::Invalid;

/// Why the database did not perform an operation.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No instance that could perform it answered in time. An append may still have been made.
    #[error("database unavailable")]
    Unavailable(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The author has no grant for the topic, or may not write the key or the value.
    #[error("permission denied: {author} may not {how} `{topic}`")]
    Denied {
        /// The principal refused.
        author: Principal,
        /// The topic.
        topic: TopicName,
        /// The access refused.
        how: Mode,
    },
    /// A batch or a subscription is invalid.
    #[error("invalid request")]
    Invalid(#[source] Invalid),
    /// No event the author may read names the body.
    #[error("no event the author may read names body {0}")]
    Unnamed(Hash),
    /// A body ended incomplete, or its bytes do not match its hash.
    #[error("body incomplete")]
    Body(#[source] schema::Error),
    /// The declaration's bucket cannot be reached through `object_store`: its URL is not
    /// `gs://<name>`, or the store cannot be built.
    #[error("unusable bucket `{url}`")]
    Bucket {
        /// The bucket's URL.
        url: String,
        /// Why `object_store` cannot build it, if it was asked to.
        #[source]
        source: Option<object_store::Error>,
    },
    /// The member's store failed.
    #[error("failed to access the database's store")]
    Store(#[source] io::Error),
    /// The member's store holds bytes this version does not read: a store of another format, or
    /// damaged data. It is refused, not read again.
    #[error("the database's store is unreadable")]
    Corrupt(#[source] io::Error),
    /// A follower holds events the primary lacks: an empty primary does not begin, and the
    /// follower does not follow, until a declaration makes one of the two another role.
    #[error("follower `{follower}` holds events to offset {offset}, and the primary to {primary}")]
    Behind {
        /// The follower.
        follower: Name,
        /// The offset of the follower's last event.
        offset: Offset,
        /// The offset of the primary's last event.
        primary: Offset,
    },
    /// A follower's event at the offset it follows from differs from the primary's event there:
    /// it holds another history, as a demoted primary does that appended events its follower
    /// never received. It does not follow until a declaration makes one of the two another role.
    #[error("the event at offset {offset} differs from the primary's")]
    Diverged {
        /// The offset.
        offset: Offset,
    },
    /// The declaration names another primary than the one that served a subscription, whose
    /// events may differ from those it yielded: the subscription ends, and a new one reads the
    /// new primary's.
    #[error("the database's primary moved from `{from}` to `{to}`")]
    Moved {
        /// The primary that served the subscription.
        from: Name,
        /// The primary the declaration names.
        to: Name,
    },
    /// Another instance, or the kernel delivering a request to it, refused the request for good.
    #[error("request refused")]
    Rejected(#[source] schema::Error),
    /// A typed topic failed on its own side.
    #[error(transparent)]
    Topic(#[from] schema::database::Error),
}

impl Error {
    /// Returns whether no instance that could perform the operation answered
    /// ([`Error::Unavailable`]), so it is attempted again.
    pub(crate) fn is_unavailable(&self) -> bool {
        matches!(self, Error::Unavailable(_))
    }

    /// Returns the error of `source`, which kept the database from answering.
    pub(crate) fn unavailable(
        source: impl Into<Box<dyn std::error::Error + Send + Sync>>,
    ) -> Error {
        Error::Unavailable(source.into())
    }

    /// Returns `error`, with which the kernel or another instance answered a request:
    /// [`Error::Unavailable`] where it is transient, and [`Error::Rejected`] otherwise.
    pub(crate) fn sent(error: schema::Error) -> Error {
        if error.is_transient() {
            Error::unavailable(error)
        } else {
            Error::Rejected(error)
        }
    }
}

/// Why no instance that could perform an operation answered, where the database itself finds it.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Unanswered {
    /// The instance refused it by a declaration older than the one the asking instance applies.
    #[error("refused by the older declaration {0}")]
    Older(u64),
}

impl Transient for Error {
    /// An unavailable database, a failed store, a follower that holds events the primary lacks,
    /// a body cut short by a transient failure and a subscription whose primary moved may answer
    /// if asked again.
    fn is_transient(&self) -> bool {
        match self {
            Error::Unavailable(_)
            | Error::Store(_)
            | Error::Behind { .. }
            | Error::Diverged { .. }
            | Error::Moved { .. } => true,
            Error::Body(error) => error.is_transient(),
            Error::Denied { .. }
            | Error::Invalid(_)
            | Error::Unnamed(_)
            | Error::Bucket { .. }
            | Error::Corrupt(_)
            | Error::Rejected(_)
            | Error::Topic(_) => false,
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Error {
        Error::Store(error)
    }
}

impl From<fjall::Error> for Error {
    fn from(error: fjall::Error) -> Error {
        Error::Store(io::Error::other(error))
    }
}

/// The database's result.
pub(crate) type Result<T, E = Error> = std::result::Result<T, E>;
