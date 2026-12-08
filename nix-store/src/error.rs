//! [`Error`], why an operation on the store failed.

use std::io;

/// Why an operation on the store failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The connection to the daemon failed or closed.
    #[error("nix daemon connection failed")]
    Daemon(#[source] io::Error),
    /// An operation was left unfinished, so the connection is no longer at an operation's start.
    #[error("nix daemon connection out of sync")]
    Unsynced,
    /// The daemon answered outside the worker protocol.
    #[error("unexpected answer of the nix daemon: {0}")]
    Protocol(String),
    /// The daemon does not trust this client, so it does not add a path from its NAR.
    #[error("nix daemon does not trust this client")]
    Untrusted,
    /// The daemon refused the operation, with nix's message.
    #[error("{0}")]
    Refused(String),
    /// A build failed, with nix's message.
    #[error("{0}")]
    Build(String),
    /// The store lacks a path.
    #[error("store lacks `{0}`")]
    Absent(String),
    /// Content read is not a NAR.
    #[error("invalid NAR: {0}")]
    Nar(String),
    /// Content read is not what `nix-store --export` writes.
    #[error("invalid export: {0}")]
    Export(String),
    /// Content failed to read: a NAR from its source, or the daemon's NAR of a path.
    #[error("failed to read content")]
    Source(#[source] io::Error),
    /// A request of locket failed.
    #[error(transparent)]
    Locket(#[from] locket::Error),
}

impl Error {
    /// Returns whether the operation may succeed if tried again: the connection to the daemon
    /// failed, or a request of locket may be sent again ([`locket::Error::Retry`]).
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Daemon(_) | Error::Unsynced => true,
            Error::Locket(error) => matches!(error, locket::Error::Retry(_)),
            Error::Source(error) => match error.get_ref().and_then(|inner| inner.downcast_ref()) {
                Some(locket::Error::Retry(_)) => true,
                Some(locket::Error::Reject(_)) => false,
                None => error.kind() != io::ErrorKind::InvalidData,
            },
            Error::Protocol(_)
            | Error::Untrusted
            | Error::Refused(_)
            | Error::Build(_)
            | Error::Absent(_)
            | Error::Nar(_)
            | Error::Export(_) => false,
        }
    }
}

/// The result of an operation on the store.
pub type Result<T, E = Error> = std::result::Result<T, E>;
