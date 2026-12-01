//! [`Error`]: what provisioning refuses or fails at.

use std::path::PathBuf;

/// What provisioning refuses or fails at.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A file of an account breaks TOML or its provider's grammar.
    #[error("failed to parse `{}`", path.display())]
    Toml {
        /// The file, infrastructure-relative.
        path: PathBuf,
        /// Where the grammar was left.
        source: toml::de::Error,
    },
    /// An account states what its provider forbids, or two resources name one object.
    #[error("{0}")]
    Declared(String),
    /// A provider's token fails to read as its credential.
    #[error("failed to read the {provider} token")]
    Token {
        /// The token's provider.
        provider: crate::Provider,
        /// What the provider's credential refused, with nothing of the token.
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// What the pass did not make: each account unread when it planned again; each kind of an
    /// account whose plan holds a failure; each account stopped at the step of a change that
    /// failed; and each resource that changed since the plan the owner was shown. Every other
    /// change was made.
    #[error("stopped: {}", .0.join("; "))]
    Stopped(Vec<String>),
}

/// A provisioning result.
pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    /// Returns a refusal of the declaration, with `message` naming what was found and expected.
    pub(crate) fn declared(message: impl Into<String>) -> Error {
        Error::Declared(message.into())
    }
}
