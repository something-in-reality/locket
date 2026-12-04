//! The crate's [`Error`].

use std::io;
use std::path::PathBuf;

/// The result of a `gateway` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What starting a gateway fails at.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The configuration cannot be read.
    #[error("failed to read gateway configuration `{}`", path.display())]
    Read {
        /// The configuration's path.
        path: PathBuf,
        /// What reading it failed at.
        source: io::Error,
    },
    /// The configuration is not the gateway's.
    #[error("invalid gateway configuration `{}`", path.display())]
    Parse {
        /// The configuration's path.
        path: PathBuf,
        /// What parsing it refused.
        source: serde_json::Error,
    },
    /// The unit's client failed to connect.
    #[error("failed to connect unit `gateway`")]
    Connect(#[source] client::Error),
}

impl Error {
    /// Returns whether starting may succeed if tried again as it is: the log did not answer.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Connect(source) => source.is_transient(),
            Error::Read { .. } | Error::Parse { .. } => false,
        }
    }
}
