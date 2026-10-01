//! The crate's error: nix failing to start or exiting unsuccessfully, a printed document departing
//! from the shape a verb reads, and text breaking nix's grammar for a value.

use std::io;
use std::process::ExitStatus;

/// The result of a `nix` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `nix` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// nix failed to start, or what it wrote failed to read.
    #[error("running `{command}`")]
    Io {
        /// The command line.
        command: String,
        /// What the operating system refused.
        source: io::Error,
    },
    /// nix exited unsuccessfully.
    #[error("expected `{command}` to succeed, found it exiting with {status}: {message}")]
    Exit {
        /// The command line.
        command: String,
        /// How nix exited.
        status: ExitStatus,
        /// The errors nix logged, without their styling.
        message: String,
    },
    /// nix printed a document that departs from the shape the verb reads.
    #[error("reading what `{command}` printed")]
    Json {
        /// The command line.
        command: String,
        /// Where the document departs from that shape.
        source: serde_json::Error,
    },
    /// The text breaks nix's grammar for the value expected.
    #[error("expected {expected}, found `{found}`")]
    Value {
        /// The value nix's grammar spells at this position.
        expected: &'static str,
        /// The text that was offered.
        found: String,
    },
}

impl Error {
    /// Returns the refusal of `found`, in [`Error::Value`].
    pub(crate) fn value(expected: &'static str, found: impl Into<String>) -> Self {
        Error::Value {
            expected,
            found: found.into(),
        }
    }
}
