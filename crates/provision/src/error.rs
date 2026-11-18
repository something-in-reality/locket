//! [`Error`]: what provisioning refuses or fails at.

use std::path::PathBuf;

/// What provisioning refuses or fails at.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// An account's file breaks TOML or its provider's grammar.
    #[error("parsing {}", path.display())]
    Toml {
        /// The account's file, infra-relative.
        path: PathBuf,
        /// Where the grammar was left.
        source: toml::de::Error,
    },
    /// The declaration states what the relations between hosts and accounts forbid.
    #[error("{0}")]
    Declared(String),
    /// A token fails to open under the root seed.
    #[error(
        "expected {path} sealed under this root for its path; seal it again with `belmont secret`"
    )]
    Sealed {
        /// The token's file, infra-relative.
        path: String,
        /// What opening it refused.
        source: identity::Error,
    },
    /// An account's token fails to read as its provider's credential.
    #[error("reading the token {path}: {message}")]
    Token {
        /// The token's file, infra-relative.
        path: String,
        /// What the provider's credential refused, with nothing of the token.
        message: String,
    },
    /// The log did not take a `Provision` record: a conflict with another run's, a refusal, or
    /// no answer.
    #[error("appending a provision record: {0}")]
    Append(String),
    /// A file of an image failed to read or write.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// A provisioning result.
pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    /// Returns a refusal of the declaration, with `message` naming what was found and expected.
    pub(crate) fn declared(message: impl Into<String>) -> Error {
        Error::Declared(message.into())
    }
}
