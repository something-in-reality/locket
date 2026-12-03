//! [`Error`]: what provisioning refuses or fails at.

use std::path::PathBuf;

/// What provisioning refuses or fails at.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A file of an account breaks TOML or its provider's grammar.
    #[error("failed to parse `{}`", path.display())]
    Toml {
        /// The file, declaration-relative.
        path: PathBuf,
        /// Where the grammar was left.
        source: toml::de::Error,
    },
    /// A zone's file states records, which what uses each name states.
    #[error("unsupported `[[records]]` in `{}`", path.display())]
    Records {
        /// The zone's file, declaration-relative.
        path: PathBuf,
    },
    /// An account states what its provider forbids, or two resources name one object.
    #[error("{0}")]
    Declared(String),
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
    /// Returns what the reader of the error can do, printed as its own `help:` line.
    #[must_use]
    pub fn help(&self) -> Option<&str> {
        match self {
            Error::Records { .. } => Some(
                "a zone's file holds its settings alone: state each record in the `locket.dns` \
                 of the module that uses its name, or of a module `[locket] modules` lists",
            ),
            Error::Toml { .. } | Error::Declared(_) | Error::Stopped(_) => None,
        }
    }

    /// Returns a refusal of the declaration, with `message`.
    pub(crate) fn declared(message: impl Into<String>) -> Error {
        Error::Declared(message.into())
    }
}
