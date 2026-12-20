//! [`Error`]: why the database did not perform an operation.

use std::io;
use std::time::Duration;

use fjall::LsmError;
use schema::database::{Hash, Offset};
use schema::declaration::Mode;
use schema::{Name, Principal, TopicName, Transient};

use crate::admit::Invalid;
use crate::store::Epoch;

/// Why the database did not perform an operation.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No instance that could perform it answered in time. The batch of an append may still have been appended.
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
    Store(#[source] Failed),
    /// The member's store holds bytes this version does not read: a store of another format, or
    /// damaged data. It is refused, not read again.
    #[error("the database's store is unreadable")]
    Corrupt(#[source] Unreadable),
    /// A follower holds events the primary lacks: an empty primary does not begin, and the
    /// follower does not follow, until another declaration is applied.
    #[error("follower `{follower}` holds events to offset {offset}, and the primary to {primary}")]
    Behind {
        /// The follower.
        follower: Name,
        /// The offset of the follower's last event.
        offset: Offset,
        /// The offset of the primary's last event.
        primary: Offset,
    },
    /// A follower's last offset is of another epoch than the primary's at that offset: it holds
    /// another history, as a demoted primary does that appended events its follower never
    /// received. It does not follow until another declaration is applied.
    #[error("the event at offset {offset} differs from the primary's")]
    Diverged {
        /// The offset.
        offset: Offset,
    },
    /// The declaration names another primary than the one that served a subscription or that a
    /// follower follows, whose events may differ from those it yielded: the subscription ends, and
    /// a new one reads the new primary's.
    #[error("the database's primary moved from `{from}` to `{to}`")]
    Moved {
        /// The primary that served the subscription.
        from: Name,
        /// The primary the declaration names.
        to: Name,
    },
    /// The primary that served a subscription holds a history that ends before the offset the
    /// subscription reached, as one whose store was lost does: the subscription ends, and a new
    /// one reads the primary's history as it is.
    #[error("the history of the database's primary `{primary}` ends before offset {offset}")]
    Rewound {
        /// The primary.
        primary: Name,
        /// The offset the subscription reached.
        offset: Offset,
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
    /// The kernel has not started the instance.
    #[error("`database` has not started")]
    Unstarted,
    /// The instance has applied no declaration.
    #[error("no declaration")]
    Undeclared,
    /// The member's store does not open: its directory cannot be created or opened.
    #[error("the database's store does not open")]
    Unopened(#[source] Failed),
    /// The member stopped: the declaration changed its host's role, or the instance closed.
    #[error("the member stopped")]
    Stopped,
    /// The primary answered without the stream its answer carries.
    #[error("the primary answered no stream")]
    Streamless,
    /// The primary ended the events a follower follows.
    #[error("the primary ended its events")]
    Ended,
    /// No answer arrived, and no chunk of a body was read or part of one stored, within the time.
    #[error("no answer, and no part of a body read or stored, within {0:?}")]
    Stalled(Duration),
    /// The primary ended a forwarded append's stream before its answer.
    #[error("the primary ended the append before its answer")]
    Unfinished,
    /// A body was released before its event was appended.
    #[error("body {0} was released before its event was appended")]
    Released(Hash),
    /// A follower received an event that is not after its last event and at or before the
    /// offset the primary reached.
    #[error("received offset {offset} is not after {last} and at or before {upto}")]
    Unordered {
        offset: Offset,
        last: Offset,
        upto: Offset,
    },
    /// The instance refused it by a declaration older than the one the asking instance applies.
    #[error("refused by the older declaration {0}")]
    Older(u64),
    /// The store's last epoch is after the epoch of a write: the member applies a declaration
    /// older than one under which the store received events.
    #[error("epoch {epoch} is before the store's last epoch {last}")]
    Superseded { epoch: Epoch, last: Epoch },
}

impl Transient for Error {
    /// An unavailable database, a store that failed for a transient cause ([`Failed`]), a body
    /// cut short by a transient failure and a subscription whose primary moved or holds a shorter
    /// history may answer if asked again. A follower that holds events the primary lacks, or
    /// another history, does not until another declaration is applied.
    fn is_transient(&self) -> bool {
        match self {
            Error::Unavailable(_) | Error::Moved { .. } | Error::Rewound { .. } => true,
            Error::Store(failed) => failed.is_transient(),
            Error::Body(error) => error.is_transient(),
            Error::Denied { .. }
            | Error::Behind { .. }
            | Error::Diverged { .. }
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
        Error::Store(Failed::Io(error))
    }
}

impl From<fjall::Error> for Error {
    /// Returns [`Error::Corrupt`] where fjall finds its files damaged, and
    /// [`Error::Store`] otherwise.
    fn from(error: fjall::Error) -> Error {
        match damaged(&error) {
            true => Error::Corrupt(Unreadable::Damaged(error)),
            false => Error::Store(Failed::Events(error)),
        }
    }
}

/// Returns whether fjall failed with `error` because its files hold bytes it does not read: a
/// journal or table whose checksum, tag, header or format does not match, data that does not
/// decompress or decode, files it cannot recover, a file that ends early or holds invalid data,
/// or a file its others name that does not exist.
fn damaged(error: &fjall::Error) -> bool {
    let invalid = |error: &io::Error| {
        matches!(
            error.kind(),
            io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof | io::ErrorKind::NotFound
        )
    };
    match error {
        fjall::Error::Io(error) | fjall::Error::Storage(LsmError::Io(error)) => invalid(error),
        fjall::Error::Storage(_)
        | fjall::Error::JournalRecovery(_)
        | fjall::Error::InvalidVersion(_)
        | fjall::Error::Decompress(_)
        | fjall::Error::InvalidTrailer
        | fjall::Error::InvalidTag(_)
        | fjall::Error::Unrecoverable => true,
        _ => false,
    }
}

impl From<object_store::Error> for Error {
    fn from(error: object_store::Error) -> Error {
        Error::Store(Failed::Bodies(error))
    }
}

/// Why the member's store failed.
#[derive(Debug, thiserror::Error)]
pub enum Failed {
    /// A file of the store, or its directory, failed.
    #[error(transparent)]
    Io(io::Error),
    /// fjall failed to read or write the events.
    #[error(transparent)]
    Events(fjall::Error),
    /// `object_store` failed to read or write a body.
    #[error(transparent)]
    Bodies(object_store::Error),
}

impl Failed {
    /// Returns whether the store may succeed if asked again: where a file operation was
    /// interrupted, timed out, or found the disk full or busy; where fjall's database is locked by
    /// another opening; and where the bucket did not answer, or did not yet admit the token
    /// federated for it, which the vendor accepts only once it learns of a new writer. A missing
    /// file, a refused permission, a poisoned or damaged database and a request the bucket
    /// refuses as invalid fail again.
    fn is_transient(&self) -> bool {
        match self {
            Failed::Io(error)
            | Failed::Events(
                fjall::Error::Io(error) | fjall::Error::Storage(LsmError::Io(error)),
            ) => io_transient(error),
            Failed::Events(error) => matches!(error, fjall::Error::Locked),
            Failed::Bodies(error) => matches!(
                error,
                object_store::Error::Generic { .. }
                    | object_store::Error::JoinError { .. }
                    | object_store::Error::PermissionDenied { .. }
                    | object_store::Error::Unauthenticated { .. }
            ),
        }
    }

    /// Returns whether the store failed in its files rather than in what they contain: a file
    /// operation on the store or its directory failed, or another opening locks fjall's
    /// database.
    pub(crate) fn is_files(&self) -> bool {
        matches!(
            self,
            Failed::Io(_)
                | Failed::Events(
                    fjall::Error::Io(_)
                        | fjall::Error::Storage(LsmError::Io(_))
                        | fjall::Error::Locked
                )
        )
    }
}

/// Returns whether a file operation that failed with `error` may succeed if attempted again.
fn io_transient(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Interrupted
            | io::ErrorKind::WouldBlock
            | io::ErrorKind::TimedOut
            | io::ErrorKind::StorageFull
            | io::ErrorKind::QuotaExceeded
            | io::ErrorKind::ResourceBusy
    )
}

/// Why the member's store is unreadable.
#[derive(Debug, thiserror::Error)]
pub enum Unreadable {
    /// The store is of another format than this version's.
    #[error("store of format {found}, expected format {}", crate::store::FORMAT)]
    Format {
        /// The store's format.
        found: u32,
    },
    /// The store holds events but no format.
    #[error("store of no format, expected format {}", crate::store::FORMAT)]
    Unformatted,
    /// A stored value is not the postcard of its type.
    #[error("stored value does not decode")]
    Value(#[source] postcard::Error),
    /// A stored key is not in the store's layout.
    #[error("malformed stored key")]
    Key,
    /// The log names an event at this offset that the store does not hold.
    #[error("logged event at offset {0} missing")]
    Missing(Offset),
    /// fjall finds the store's files damaged.
    #[error("store's files are damaged")]
    Damaged(#[source] fjall::Error),
    /// fjall panicked opening the store's files, as it does on some damaged files.
    #[error("store's files are damaged: fjall panicked: {0}")]
    Panicked(String),
    /// The store holds events to an offset before the last one a write stored: its files lost
    /// the events after it.
    #[error("store holds events to offset {held}, but stored events to offset {written}")]
    Lost {
        /// The offset of the store's last event.
        held: Offset,
        /// The offset of the last event a write stored.
        written: Offset,
    },
    /// The file that holds the offset of the last event a write stored holds anything but an
    /// offset.
    #[error("the store's last offset does not decode")]
    Written,
}

/// The database's result.
pub(crate) type Result<T, E = Error> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_store_is_transient_only_for_a_transient_cause() {
        let io = |kind| Error::from(io::Error::from(kind));
        assert!(io(io::ErrorKind::TimedOut).is_transient());
        assert!(io(io::ErrorKind::StorageFull).is_transient());
        assert!(!io(io::ErrorKind::NotFound).is_transient());
        assert!(!io(io::ErrorKind::PermissionDenied).is_transient());
        let events = |error| Error::Store(Failed::Events(error));
        assert!(events(fjall::Error::Locked).is_transient());
        assert!(events(fjall::Error::Io(io::ErrorKind::Interrupted.into())).is_transient());
        assert!(!events(fjall::Error::Poisoned).is_transient());
        let generic = object_store::Error::Generic {
            store: "GCS",
            source: "connection reset".into(),
        };
        assert!(Error::from(generic).is_transient());
        let missing = object_store::Error::NotFound {
            path: "bodies/a".to_owned(),
            source: "404".into(),
        };
        assert!(!Error::from(missing).is_transient());
    }
}
