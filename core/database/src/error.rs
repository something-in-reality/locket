//! [`Error`]: why the database did not perform an operation, and [`Unreadable`]: what it cannot
//! read in its directory.

use std::{fs, io};

use schema::database::Position;
use schema::{Caller, Interface, TopicName, Transient};

use crate::admit::Invalid;

/// Why the database did not perform an operation.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// The database is not open: the declaration places it on another host, or it is starting.
    #[error("the database is not open here")]
    Closed,
    /// The directory did not open, for this reason. Every caller is told it, because no status is
    /// published while the database is closed.
    #[error("the database did not open: {0}")]
    Unopened(String),
    /// The topic is not the caller's ([`owns`](schema::declaration::Declaration::owns)).
    #[error("`{topic}` is not a topic of {by}")]
    Foreign {
        /// The topic.
        topic: TopicName,
        /// The caller.
        by: Caller,
    },
    /// The batch is past a limit, or holds a removal with a file.
    #[error(transparent)]
    Invalid(#[from] Invalid),
    /// The topic does not take an event of the batch from its writer
    /// ([`takes`](schema::declaration::takes)).
    #[error("`{topic}` does not take this event from {by}")]
    Untaken {
        /// The topic.
        topic: TopicName,
        /// The writer.
        by: Caller,
    },
    /// The read begins after a position that this database never gave, as one does after the
    /// database is restored from an older copy.
    #[error("position {0} is not of this database")]
    Elsewhere(Position),
    /// The event has no file, or the database no longer keeps the event or its file.
    #[error("no file is kept for the event of `{topic}` at position {position}")]
    Fileless {
        /// The topic.
        topic: TopicName,
        /// The position.
        position: Position,
    },
    /// The request says a put has a file, and has no stream for it.
    #[error("a put's file has no bytes")]
    Streamless,
    /// The bytes of a put's file ended with an error.
    #[error("the file's bytes ended early")]
    Incomplete(#[source] schema::Error),
    /// Another process has the directory open, or it cannot be locked.
    #[error("failed to lock the database's directory, which one process has open at a time")]
    Lock(#[from] fs::TryLockError),
    /// The host's disk failed.
    #[error("failed to access the database's directory")]
    Io(#[from] io::Error),
    /// The directory holds something this version does not read.
    #[error(transparent)]
    Unreadable(#[from] Unreadable),
    /// The request is none that the database answers.
    #[error("`database` has no function `{function}` of `{interface}`")]
    Unhandled {
        /// The interface.
        interface: Interface,
        /// The function.
        function: String,
    },
}

/// What the database cannot read in its directory.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Unreadable {
    /// The file `events` is in another format.
    #[error("the database's format is {0}, which this version does not read")]
    Format(u32),
    /// The directory holds the files of events and no file `events`, as an incomplete copy does.
    #[error(
        "the database's files are here, and its events are missing; stop the service `locket`, \
         restore the whole directory from this host's backup, and start it again"
    )]
    Missing,
    /// The file `events` is damaged before its last frame, where no power cut reaches.
    #[error(
        "the database's events are damaged at byte {0}; stop the service `locket`, restore the \
         directory from this host's backup, and start it again"
    )]
    Damaged(u64),
}

impl Transient for Error {
    /// A closed database may open, another process may end, a failed disk may be repaired or
    /// emptied, and a file cut short may be sent again where its writer's failure was transient.
    fn is_transient(&self) -> bool {
        match self {
            Error::Closed | Error::Unopened(_) | Error::Lock(_) | Error::Io(_) => true,
            Error::Incomplete(error) => error.is_transient(),
            Error::Foreign { .. }
            | Error::Invalid(_)
            | Error::Untaken { .. }
            | Error::Elsewhere(_)
            | Error::Fileless { .. }
            | Error::Streamless
            | Error::Unreadable(_)
            | Error::Unhandled { .. } => false,
        }
    }
}
