//! The crate's error: nix failing to start or exiting unsuccessfully, a printed document departing
//! from the shape a verb reads, text breaking nix's grammar for a value, and the daemon failing to
//! answer, refusing an operation, reporting a build failed, or withholding the trust an operation
//! takes.

use std::io;
use std::path::PathBuf;
use std::process::ExitStatus;

use crate::nar_hash::NarHash;
use crate::store_path::StorePath;

/// The result of a `nix` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `nix` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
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
    /// The connection to the daemon failed to open or to transfer, or a broken operation closed
    /// it.
    #[error("talking to the nix daemon")]
    Daemon(#[source] io::Error),
    /// The daemon answered outside the worker protocol.
    #[error("expected the nix daemon to answer {expected}, found {found}")]
    Protocol {
        /// What the protocol answers at this point.
        expected: &'static str,
        /// What the daemon answered.
        found: String,
    },
    /// The daemon refused an operation, for the reason it gave.
    #[error("expected the nix daemon to complete the operation, found it refusing: {message}")]
    Refused {
        /// The daemon's reason, stripped of its styling.
        message: String,
    },
    /// nix reports a build failed: the derivations that failed and the lines that carry why.
    #[error("expected nix to build, found the build failing:\n{message}")]
    Build {
        /// Each failed derivation with its status and nix's reason, the errors nix logged, and
        /// the last lines of the build's log that name an error or a signal, stripped of their
        /// styling.
        message: String,
    },
    /// The daemon withholds its trust from this client, which adding a path without a signature
    /// takes.
    #[error(
        "expected the nix daemon to trust this client to add {store_path} without a signature, \
         found it withholding trust; run as root, or as a user in nix's `trusted-users`"
    )]
    Trust {
        /// The path.
        store_path: StorePath,
    },
    /// The daemon withholds its trust from this client, which setting a restricted setting takes.
    #[error(
        "expected the nix daemon to trust this client to set `{setting}`, found it withholding \
         trust; run as root, or as a user in nix's `trusted-users`"
    )]
    Restricted {
        /// The setting.
        setting: String,
    },
    /// A machines file nix's `builders` setting names failed to read.
    #[error("reading the machines file {}", path.display())]
    Machines {
        /// The file.
        path: PathBuf,
        /// What the operating system refused.
        source: io::Error,
    },
    /// A NAR handed to the daemon failed to read.
    #[error("reading the NAR handed to the nix daemon")]
    Source(#[source] io::Error),
    /// The sink a NAR from the daemon was written to failed.
    #[error("writing the NAR the nix daemon sent")]
    Sink(#[source] io::Error),
    /// The NAR the daemon sent hashes to other than what the store records of its path.
    #[error("expected the NAR of {store_path} to hash to {expected}, found {found}")]
    NarHash {
        /// The path.
        store_path: StorePath,
        /// What the store records.
        expected: NarHash,
        /// What the NAR hashes to.
        found: NarHash,
    },
    /// A path the store refers to is absent from it.
    #[error("expected {store_path} in the store, found it absent")]
    Absent {
        /// The path.
        store_path: StorePath,
    },
    /// A link failed to resolve.
    #[error("resolving the link {}", path.display())]
    Link {
        /// The link.
        path: PathBuf,
        /// What the operating system refused.
        source: io::Error,
    },
    /// The link that keeps a built output from the garbage collector failed to write.
    #[error("linking {}", path.display())]
    OutLink {
        /// The link.
        path: PathBuf,
        /// What the operating system refused.
        source: io::Error,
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
