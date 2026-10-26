//! The crate's error: a path failing to resolve, nix failing to start or exiting unsuccessfully, a
//! printed document departing from the shape a verb reads, and text breaking nix's grammar for a
//! value.

use std::io;
use std::path::PathBuf;
use std::process::ExitStatus;

/// The result of a `nix` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `nix` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A path a verb hands nix failed to resolve.
    #[error("resolving {}", path.display())]
    Path {
        /// The path.
        path: PathBuf,
        /// What the operating system refused.
        source: io::Error,
    },
    /// nix failed to start, or what it read or wrote failed to transfer.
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
        /// The errors nix logged, stripped of their styling, and the lines other programs wrote to
        /// its standard error, in the order they arrived.
        message: String,
    },
    /// nix printed a document that departs from the shape the verb reads.
    #[error("reading what `{command}` printed, which begins `{document}`")]
    Json {
        /// The command line.
        command: String,
        /// The document's first characters.
        document: String,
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
