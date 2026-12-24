use std::io;

use schema::Transient;

/// The result of a call.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Why a call has no answer.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The endpoint was not bound.
    #[error("failed to bind the endpoint")]
    Bind(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The other host does not admit this one.
    #[error("not admitted")]
    Refused,
    /// The call was not made.
    #[error("no connection")]
    Unreached(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The call was made, and may have been handled.
    #[error("connection lost")]
    Lost(#[source] io::Error),
    /// The request or the answer has a value or a chunk that is longer than a frame may be.
    #[error("more than {} MiB in one value", crate::frame::LONGEST >> 20)]
    TooLarge,
    /// The error that the other side answered.
    #[error(transparent)]
    Answered(schema::Error),
}

impl Transient for Error {
    /// Returns whether the call may be answered later. A host that is refused may be declared by
    /// then.
    fn is_transient(&self) -> bool {
        match self {
            Error::Bind(_) | Error::Refused | Error::Unreached(_) | Error::Lost(_) => true,
            Error::TooLarge => false,
            Error::Answered(error) => error.is_transient(),
        }
    }
}
