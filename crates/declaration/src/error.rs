//! The crate's [`Error`].

use std::path::PathBuf;

use identity::{Id, Locket, Name};

/// The result of a `declaration` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `declaration` refuses.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// An I/O error.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The walk of the declaration failed, or an ignore file failed to parse.
    #[error(transparent)]
    Ignore(#[from] ignore::Error),
    /// A document breaks TOML or its grammar.
    #[error("failed to parse `{}`", path.display())]
    Toml {
        /// The document that was parsed.
        path: PathBuf,
        /// Where the grammar was left.
        source: toml::de::Error,
    },
    /// An account of `accounts/` breaks its provider's grammar.
    #[error(transparent)]
    Provision(#[from] provision::Error),
    /// The text is not a value of the kind expected.
    #[error("invalid `{found}`: expected {expected}")]
    Value {
        /// What the grammar spells at this position.
        expected: &'static str,
        /// The text that was offered.
        found: String,
    },
    /// The declaration or its tree breaks the grammar's relations.
    #[error("{statement}")]
    Declared {
        /// What the declaration breaks.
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
    /// The root given derives another locket id than a host's membership names: the locket was
    /// created under another key.
    #[error("mismatched key: it derives locket id {derived}, not {locked}")]
    Root {
        /// The locket id the membership names.
        locked: Id<Locket>,
        /// The locket id the key given derives.
        derived: Id<Locket>,
    },
    /// A key or a seal failed in `identity`.
    #[error(transparent)]
    Identity(#[from] identity::Error),
    /// `protocol` refused the hosts the roles name, or a managed file's path.
    #[error(transparent)]
    Topology(#[from] protocol::Error),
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

    /// Returns what the error's reader can do, which follows it as its own `help:` line.
    #[must_use]
    pub fn help(&self) -> Option<&str> {
        match self {
            Error::Declared { help, .. } => help.as_deref(),
            Error::Root { .. } => Some("set `LOCKET_KEY` to the key the locket was created with"),
            Error::Provision(error) => error.help(),
            _ => None,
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

/// Returns `error` as the terminal shows it: its chain, then the first help in it on a line of
/// its own.
#[cfg(test)]
pub(crate) fn render(error: &Error) -> String {
    let chain: Vec<&dyn std::error::Error> =
        std::iter::successors(Some(error as &dyn std::error::Error), |e| e.source()).collect();
    let said = chain
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ");
    let help = chain
        .iter()
        .find_map(|e| e.downcast_ref::<Error>().and_then(Error::help));
    match help {
        Some(help) => format!("{said}\n  help: {help}"),
        None => said,
    }
}
