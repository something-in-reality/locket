//! The crate's error: the declaration naming no such host, a tree failing to export, and nix
//! failing to evaluate or to answer.

/// The result of a `build` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `build` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A temporary file or directory failed to write.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The declaration or the repository refused.
    #[error(transparent)]
    Lock(Box<lock::Error>),
    /// nix refused.
    #[error(transparent)]
    Nix(#[from] nix::Error),
}

impl From<lock::Error> for Error {
    fn from(error: lock::Error) -> Self {
        Error::Lock(Box::new(error))
    }
}
