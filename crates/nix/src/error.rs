//! The crate's [`Error`].

use std::io;
use std::process::ExitStatus;

use crate::nar_hash::NarHash;
use crate::store_path::StorePath;

/// The result of a `nix` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `nix` refuses.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// An operation of the operating system on a nix process or a file failed.
    #[error("failed to {action} `{subject}`")]
    Io {
        /// The operation, as `run` or `resolve link`.
        action: &'static str,
        /// The command line or the file.
        subject: String,
        /// What the operating system refused.
        source: io::Error,
    },
    /// nix exited unsuccessfully.
    #[error("`{command}` failed with {status}: {message}")]
    Exit {
        /// The command line.
        command: String,
        /// How nix exited.
        status: ExitStatus,
        /// The errors nix logged and other programs' lines on its standard error, in order,
        /// stripped of styling.
        message: String,
    },
    /// nix printed JSON other than what the command reads.
    #[error("invalid output of `{command}`, beginning `{document}`")]
    Json {
        /// The command line.
        command: String,
        /// The document's first characters.
        document: String,
        /// Where the document departs from what is read.
        source: serde_json::Error,
    },
    /// The text is not a value of the kind expected, in nix's grammar.
    #[error("invalid `{found}`: expected {expected}")]
    Value {
        /// The value nix's grammar spells at this position.
        expected: &'static str,
        /// The text that was offered.
        found: String,
    },
    /// An I/O error on the connection to the daemon, or the connection is closed.
    #[error("failed to talk to the nix daemon")]
    Daemon(#[source] io::Error),
    /// The daemon answered outside the worker protocol.
    #[error("unexpected answer from the nix daemon: expected {expected}, found {found}")]
    Protocol {
        /// What the protocol answers at this point.
        expected: &'static str,
        /// What the daemon answered.
        found: String,
    },
    /// The daemon refused an operation, for the reason it gave.
    #[error("the nix daemon refused the operation: {message}")]
    Refused {
        /// The daemon's reason, stripped of its styling.
        message: String,
    },
    /// A build failed.
    #[error("build failed:\n{message}")]
    Build {
        /// Each failed derivation with its status and reason, the errors nix logged, and the
        /// build log's last lines naming an error or a signal, stripped of styling.
        message: String,
    },
    /// The daemon does not trust this client to add an unsigned path.
    #[error("unsigned `{store_path}` not permitted: user not in nix's `trusted-users`")]
    Trust {
        /// The path.
        store_path: StorePath,
    },
    /// Reading a NAR to send to the daemon failed.
    #[error("failed to read the NAR for the nix daemon")]
    Source(#[source] io::Error),
    /// Writing a NAR from the daemon failed.
    #[error("failed to write the NAR from the nix daemon")]
    Sink(#[source] io::Error),
    /// A NAR from the daemon does not match the hash the store records for its path.
    #[error("mismatched NAR hash for `{store_path}`: expected {expected}, found {found}")]
    NarHash {
        /// The path.
        store_path: StorePath,
        /// What the store records.
        expected: NarHash,
        /// What the NAR hashes to.
        found: NarHash,
    },
    /// A path the store refers to is absent from it.
    #[error("store path `{store_path}` not found")]
    Absent {
        /// The path.
        store_path: StorePath,
    },
}

impl Error {
    /// Returns whether the operation that failed may succeed when tried again as it is: the
    /// connection to the daemon, a NAR's source or its sink failed. Every other failure stands
    /// until what was asked or what the store holds changes.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Daemon(_) | Error::Source(_) | Error::Sink(_) => true,
            Error::Io { .. }
            | Error::Exit { .. }
            | Error::Json { .. }
            | Error::Value { .. }
            | Error::Protocol { .. }
            | Error::Refused { .. }
            | Error::Build { .. }
            | Error::Trust { .. }
            | Error::NarHash { .. }
            | Error::Absent { .. } => false,
        }
    }

    /// Returns an [`Error::Value`] for `found`.
    pub(crate) fn value(expected: &'static str, found: impl Into<String>) -> Self {
        Error::Value {
            expected,
            found: found.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A failed connection, source or sink is tried again; the daemon's refusal stands.
    #[test]
    fn transient_failures_are_the_streams() {
        let io = || io::Error::from(io::ErrorKind::ConnectionReset);
        assert!(Error::Daemon(io()).is_transient());
        assert!(Error::Source(io()).is_transient());
        assert!(Error::Sink(io()).is_transient());
        let refused = Error::Refused {
            message: String::from("path is not valid"),
        };
        assert!(!refused.is_transient());
        assert!(!Error::value("a store path", "x").is_transient());
    }
}
