//! The crate's [`Error`].

use std::io;
use std::path::PathBuf;

/// The result of a `gateway` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// An error starting or serving a gateway.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The configuration cannot be read.
    #[error("failed to read gateway configuration `{}`", path.display())]
    Read {
        /// The configuration's path.
        path: PathBuf,
        /// The I/O error.
        source: io::Error,
    },
    /// The configuration is not the gateway's.
    #[error("invalid gateway configuration `{}`", path.display())]
    Parse {
        /// The configuration's path.
        path: PathBuf,
        /// The parse error.
        source: serde_json::Error,
    },
    /// The locket's relay cannot start, as while its QUIC port is bound.
    #[error("failed to start relay")]
    Relay(#[source] iroh_relay::server::SpawnError),
    /// The locket's relay stopped: a task of its server ended.
    #[error("relay stopped")]
    Stopped(#[source] Option<iroh_relay::server::SupervisorError>),
}

impl Error {
    /// Returns whether starting again unchanged may succeed: never.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Read { .. } | Error::Parse { .. } | Error::Relay(_) | Error::Stopped(_) => false,
        }
    }
}
