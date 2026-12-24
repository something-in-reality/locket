//! [`Error`]: why the database did not perform an operation.

use std::io;
use std::path::PathBuf;

use schema::database::Position;
use schema::identity::{Id, Locket};
use schema::{Caller, Interface, TopicName, Transient};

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
    /// The read begins after a position that this database never gave, as one does after the
    /// database is restored from an older copy.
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
    /// The event names a file that was never stored, or that was deleted as no event named it.
    #[error("no file `{0}` is stored; store it again")]
    Unstored(schema::database::Id),
    /// The request to store a file has no stream.
    #[error("the file has no bytes")]
    Streamless,
    /// The bytes of a file ended with an error.
    #[error("the file's bytes ended early")]
    Incomplete(#[source] schema::Error),
    /// Another process took the log since this one had it.
    #[error(
        "another `locketd` of this locket took the log, as that of a copy of this machine does; it is \
         opened here again at the next deploy, or once `locketd` starts again"
    )]
    Owned,
    /// The storage's log is older than the host's copy of it, or gone.
    #[error(
        "the storage has no log, or one that ends before this host's copy of it. If the locket had \
         another storage until now, the log is still there: stop `locketd` on this host, copy the \
         folders `log` and `files` from there to here, and start it again. To have the log made from \
         the copy: sudo mv \"{0}/copy\" \"{0}/restore\". To go on with what the storage has: sudo rm \
         \"{0}/copy\"",
        directory.display()
    )]
    Lost { directory: PathBuf },
    /// The storage is another locket's.
    #[error(
        "the storage has the log of another locket, whose id is {locket}; give this one a storage of \
         its own"
    )]
    Foreigner { locket: Id<Locket> },
    /// The log is damaged, or in a format this version does not read.
    #[error(
        "this version cannot read the log. To have it made again from the last copy: sudo mv \
         \"{0}/copy\" \"{0}/restore\"",
        directory.display()
    )]
    Unreadable {
        directory: PathBuf,
        source: Box<slatedb::Error>,
    },
    /// The copy to restore cannot be read, for this reason.
    #[error("the copy of the log cannot be restored: {0}")]
    Copy(&'static str),
    /// A value of the log or its copy is not what this version writes.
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
    /// The log closed before the storage answered an append, whose events would begin at `first`.
    #[error("the log closed before the storage answered; the events may be there")]
    Unknown {
        /// The position of the first event.
        first: Position,
        source: Box<Error>,
    },
    /// The host's disk failed.
    #[error("failed to access the database's directory")]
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
        Error::Log(Box::new(error))
    }
}

impl Transient for Error {
    /// A closed database may open, a storage may answer again, and a file cut short may be sent
    /// again where its writer's failure was transient.
    fn is_transient(&self) -> bool {
        match self {
            Error::Closed
            | Error::Stopped(_)
            | Error::Owned
            | Error::Unanswered
            | Error::Storage(_)
            | Error::Log(_)
            | Error::Unknown { .. }
            | Error::Io(_) => true,
            Error::Incomplete(error) => error.is_transient(),
            Error::Foreign { .. }
            | Error::Invalid(_)
            | Error::Untaken { .. }
            | Error::Elsewhere(_)
            | Error::Fileless { .. }
            | Error::Past { .. }
            | Error::Unstored(_)
            | Error::Streamless
            | Error::Lost { .. }
            | Error::Foreigner { .. }
            | Error::Unreadable { .. }
            | Error::Copy(_)
            | Error::Undecodable(_)
            | Error::Unaddressed(_)
            | Error::Unhandled { .. } => false,
        }
    }
}
