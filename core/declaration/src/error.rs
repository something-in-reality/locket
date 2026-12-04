//! The crate's [`Error`].

use std::path::PathBuf;

use identity::{Id, Locket, Name};

/// The result of a `declaration` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// An error reading a locket's files.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// An I/O error.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The walk of the directory failed, or an ignore file failed to parse.
    #[error(transparent)]
    Ignore(#[from] ignore::Error),
    /// A document breaks TOML or its grammar.
    #[error("failed to parse `{}`", path.display())]
    Toml {
        /// The document.
        path: PathBuf,
        /// Where the grammar was left.
        source: toml::de::Error,
    },
    /// The text is not a value of the kind expected.
    #[error("invalid `{found}`: expected {expected}")]
    Value {
        /// What the grammar spells at this position.
        expected: &'static str,
        /// The text offered.
        found: String,
    },
    /// The locket or its directory breaks the grammar's relations.
    #[error("{statement}")]
    Declared {
        /// What is broken.
        statement: String,
        /// What its reader can do, printed as its own `help:` line.
        help: Option<String>,
    },
    /// A host's imports break the tree's relations.
    #[error("host `{host}`")]
    Host {
        /// The host.
        host: Name,
        /// What its imports break.
        source: Box<Error>,
    },
    /// The locket declares no host of this name.
    #[error("unknown host `{host}` in locket `{locket}`")]
    UnknownHost {
        /// The locket.
        locket: Name,
        /// The host asked for.
        host: Name,
    },
    /// A sealed file fails to decode.
    #[error("failed to read sealed file `{}`", path.display())]
    Sealed {
        /// The file.
        path: PathBuf,
        /// What the decoding refused.
        source: identity::Error,
    },
    /// The key derives another locket id than the membership names: the locket was made under
    /// another key.
    #[error("mismatched key: it derives locket id {derived}, not {pinned}")]
    Root {
        /// The locket id the membership names.
        pinned: Id<Locket>,
        /// The locket id the key derives.
        derived: Id<Locket>,
    },
    /// A key or a seal failed in `identity`.
    #[error(transparent)]
    Identity(#[from] identity::Error),
}

impl Error {
    /// Returns an [`Error::Declared`] stating `statement`.
    pub(crate) fn declared(statement: impl Into<String>) -> Self {
        Error::Declared {
            statement: statement.into(),
            help: None,
        }
    }

    /// Returns an [`Error::Declared`] stating `statement`, with `help`.
    pub(crate) fn declared_with_help(
        statement: impl Into<String>,
        help: impl Into<String>,
    ) -> Self {
        Error::Declared {
            statement: statement.into(),
            help: Some(help.into()),
        }
    }

    /// Returns an [`Error::Value`] for `found`.
    pub(crate) fn value(expected: &'static str, found: impl Into<String>) -> Self {
        Error::Value {
            expected,
            found: found.into(),
        }
    }

    /// Returns what the error's reader can do, which follows it as its own `help:` line.
    #[must_use]
    pub fn help(&self) -> Option<&str> {
        match self {
            Error::Declared { help, .. } => help.as_deref(),
            Error::Host { source, .. } => source.help(),
            Error::Root { .. } => Some("set `LOCKET_KEY` to the key the locket was made with"),
            _ => None,
        }
    }
}

/// Returns `error` as the terminal shows it: its chain joined, then its help on a line of its own.
#[cfg(test)]
pub(crate) fn render(error: &Error) -> String {
    let chain: Vec<String> =
        std::iter::successors(Some(error as &dyn std::error::Error), |e| e.source())
            .map(ToString::to_string)
            .collect();
    match error.help() {
        Some(help) => format!("{}\n  help: {help}", chain.join(": ")),
        None => chain.join(": "),
    }
}
