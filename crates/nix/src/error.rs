//! The crate's [`Error`].

use std::io;
use std::path::PathBuf;
use std::process::ExitStatus;

use crate::nar_hash::NarHash;
use crate::store_path::StorePath;

/// The result of a `nix` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `nix` refuses.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// An I/O error running nix.
    #[error("failed to run `{command}`")]
    Io {
        /// The command line.
        command: String,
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
    #[error("expected {expected}, found `{found}`")]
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
    /// A machines file named by nix's `builders` setting cannot be read.
    #[error("failed to read machines file `{}`", path.display())]
    Machines {
        /// The file.
        path: PathBuf,
        /// What the operating system refused.
        source: io::Error,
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
    /// A link cannot be resolved.
    #[error("failed to resolve link `{}`", path.display())]
    Link {
        /// The link.
        path: PathBuf,
        /// What the operating system refused.
        source: io::Error,
    },
    /// The garbage collector root of a built output cannot be written.
    #[error("failed to write link `{}`", path.display())]
    OutLink {
        /// The link.
        path: PathBuf,
        /// What the operating system refused.
        source: io::Error,
    },
}

impl Error {
    /// Returns an [`Error::Value`] for `found`.
    pub(crate) fn value(expected: &'static str, found: impl Into<String>) -> Self {
        Error::Value {
            expected,
            found: found.into(),
        }
    }
}
