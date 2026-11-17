//! The crate's one [`Error`].

use std::path::PathBuf;

/// The result of a step of provisioning.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What provisioning refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A declaration's file or directory did not read; the error names its path.
    #[error(transparent)]
    Read(#[from] std::io::Error),
    /// A directory of declarations holds an entry other than the files its place takes.
    #[error("{path}: expected {expected}")]
    Entry {
        /// The entry.
        path: PathBuf,
        /// What the directory takes.
        expected: &'static str,
    },
    /// A declaration file does not parse into its type.
    #[error("{path} does not parse as a declaration")]
    Parse {
        /// The file.
        path: PathBuf,
        /// Where the TOML departs from the declaration's type.
        #[source]
        source: toml::de::Error,
    },
    /// Two declared objects of one kind share a key.
    #[error("{kind} `{key}` is declared twice")]
    Duplicate {
        /// The kind's name.
        kind: &'static str,
        /// The key both objects carry.
        key: String,
    },
    /// A tunnel's hostname lies outside every declared zone.
    #[error("hostname `{hostname}` lies outside every declared zone")]
    Zone {
        /// The hostname.
        hostname: String,
    },
    /// An API refused a request, or answered in a shape its client does not read.
    #[error("{provider} refused to {operation}")]
    Api {
        /// The provider whose API answered.
        provider: &'static str,
        /// The operation, with the object it names.
        operation: String,
        /// The client's error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// A plan names an operation its kind's API does not perform.
    #[error("{kind} does not {operation}")]
    Unsupported {
        /// The kind's name.
        kind: &'static str,
        /// The operation: create, update or delete.
        operation: &'static str,
    },
    /// A kind's plan is not empty after its changes were applied.
    #[error("{kind} did not converge; still planned:\n{changes}")]
    Convergence {
        /// The kind's name.
        kind: &'static str,
        /// The changes the second plan holds, one per line.
        changes: String,
    },
    /// A value did not convert to or from JSON.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}
