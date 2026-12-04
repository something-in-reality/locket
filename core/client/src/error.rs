//! The crate's [`Error`].

use identity::Id;

/// The result of a `client` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What connecting a unit's [`Client`](crate::Client) fails at.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// systemd passed the process no credentials directory.
    #[error("no systemd credentials: `$CREDENTIALS_DIRECTORY` is unset")]
    Credentials,
    /// The unit's credential cannot be read.
    #[error("failed to read unit credential")]
    Credential(#[source] identity::Error),
    /// The unit's endpoint cannot bind.
    #[error("failed to bind unit endpoint")]
    Bind(#[source] net::Error),
    /// The unit's blob store on disk cannot be opened.
    #[error("failed to open blob store")]
    Blobs(#[source] blob::Error),
    /// The log refused or did not answer the unit's fold of the `declaration` topic.
    #[error("failed to fold `declaration`")]
    Log(#[source] log::Error),
    /// The newest `Declaration` does not name the unit.
    #[error("unit `{unit}` not declared")]
    Undeclared {
        /// The unit's id.
        unit: Id<identity::Unit>,
    },
}

impl Error {
    /// Returns whether connecting may succeed if tried again as it is: the log did not answer, or
    /// the blob store's failure is transient.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Log(source) => source.is_transient(),
            Error::Blobs(source) => source.is_transient(),
            Error::Credentials
            | Error::Credential(_)
            | Error::Bind(_)
            | Error::Undeclared { .. } => false,
        }
    }
}
