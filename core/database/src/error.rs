//! [`Error`]: why the database did not perform an operation.

use std::io;

use schema::database::Position;
use schema::{Caller, Interface, TopicName, Transient};
use slatedb::{CloseReason, ErrorKind};

use crate::admit::Invalid;
use crate::storage::Unaddressed;

/// Why the database did not perform an operation.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// The database is not open: the declaration places it on another host, or it is starting.
    #[error("the database is not open here")]
    Closed,
    /// The database takes no event and may give none, for this reason, and goes on by itself. Every
    /// caller is told it, because no status is published meanwhile.
    #[error("the database has stopped: {0}")]
    Stopped(String),
    /// The topic is not the caller's ([`owns`](schema::declaration::Declaration::owns)).
    #[error("`{topic}` is not a topic of {by}")]
    Foreign { topic: TopicName, by: Caller },
    /// The batch is past a limit, or holds a removal with a file.
    #[error(transparent)]
    Invalid(#[from] Invalid),
    /// The topic does not take an event of the batch from its writer
    /// ([`takes`](schema::declaration::takes)).
    #[error("`{topic}` does not take this event from {by}")]
    Untaken { topic: TopicName, by: Caller },
    /// The read begins after a position that this log has not reached, as where another log took the
    /// place of the one before.
    #[error("position {0} is not of this database")]
    Elsewhere(Position),
    /// The event has no file, or the database no longer keeps the event or its file.
    #[error("no file is kept for the event of `{topic}` at position {position}")]
    Fileless {
        topic: TopicName,
        position: Position,
    },
    /// The file ends before the byte that is read from.
    #[error("the file has {size} bytes, and is read from byte {start}")]
    Past {
        /// The first byte of the read.
        start: u64,
        size: u64,
    },
    /// The append is so old that the log no longer knows whether it has it.
    #[error("the append `{0}` is over a week old")]
    Old(schema::database::Id),
    /// The event names a file that was never stored, or that was deleted as no event named it.
    #[error("no file `{0}` is stored; store it again")]
    Unstored(schema::database::Id),
    /// The bytes of a file ended with an error.
    #[error("the file's bytes ended early")]
    Incomplete(#[source] schema::Error),
    /// Another process opened the log since this one had it.
    #[error("another process opened the log; it is opened here again in ten minutes")]
    Taken,
    /// SlateDB closed the log.
    #[error("the log closed after a failure")]
    Ended,
    /// The storage lacks what keeps two processes from writing the log at once.
    #[error("the storage creates an object that is there already (`If-None-Match: *`)")]
    Unconditional,
    /// A value of the log is not what this version writes.
    #[error("the log holds a value that this version does not read")]
    Undecodable(#[from] postcard::Error),
    /// The storage's address is wrong.
    #[error(transparent)]
    Unaddressed(#[from] Unaddressed),
    /// The storage did not answer in time.
    #[error("the storage does not answer")]
    Unanswered,
    /// The storage failed. Its error says what caused it.
    #[error("the storage failed: {0}")]
    Storage(object_store::Error),
    /// The log closed, or SlateDB failed.
    #[error("the log failed")]
    Log(#[source] Box<slatedb::Error>),
    /// The storage is a folder, and the host's disk failed.
    #[error("failed to access the storage's folder")]
    Io(#[from] io::Error),
    /// The request is none that the database answers.
    #[error("`database` has no function `{function}` of `{interface}`")]
    Unhandled {
        interface: Interface,
        function: String,
    },
}

impl From<object_store::Error> for Error {
    fn from(error: object_store::Error) -> Error {
        Error::Storage(error)
    }
}

impl From<slatedb::Error> for Error {
    fn from(error: slatedb::Error) -> Error {
        match error.kind() {
            ErrorKind::Closed(CloseReason::Fenced) => Error::Taken,
            _ => Error::Log(Box::new(error)),
        }
    }
}

impl Transient for Error {
    /// A closed database may open, a storage may answer again, and a file cut short may be sent
    /// again where its writer's failure was transient.
    fn is_transient(&self) -> bool {
        match self {
            Error::Closed
            | Error::Stopped(_)
            | Error::Taken
            | Error::Ended
            | Error::Unanswered
            | Error::Storage(_)
            | Error::Log(_)
            | Error::Io(_) => true,
            Error::Incomplete(error) => error.is_transient(),
            Error::Foreign { .. }
            | Error::Invalid(_)
            | Error::Untaken { .. }
            | Error::Elsewhere(_)
            | Error::Fileless { .. }
            | Error::Past { .. }
            | Error::Old(_)
            | Error::Unstored(_)
            | Error::Unconditional
            | Error::Undecodable(_)
            | Error::Unaddressed(_)
            | Error::Unhandled { .. } => false,
        }
    }
}
