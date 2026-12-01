//! The crate's error: a declaration that breaks its grammar or its relations, and the failures of
//! the tools underneath.

use std::path::PathBuf;

use identity::{Cluster, Id, Name};

/// The result of a `declaration` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `declaration` refuses.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A file failed to read or write.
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
    /// An account of `services/` breaks its provider's grammar.
    #[error(transparent)]
    Provision(#[from] provision::Error),
    /// The text breaks the grammar's spelling of a value.
    #[error("expected {expected}, found `{found}`")]
    Value {
        /// What the grammar spells at this position.
        expected: &'static str,
        /// The text that was offered.
        found: String,
    },
    /// The declaration or its tree states what the grammar's relations forbid: a role naming an
    /// undeclared host, an import no root holds, a path two sources claim.
    #[error("{0}")]
    Declared(String),
    /// A host's imports break the tree's relations.
    #[error("host `{host}`")]
    Host {
        /// The host.
        host: Name,
        /// What its imports break.
        source: Box<Error>,
    },
    /// The cluster declares no host of this name.
    #[error("unknown host `{host}` in cluster `{cluster}`")]
    UnknownHost {
        /// The cluster.
        cluster: Name,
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
    /// The root given derives another cluster id than a host's membership names: the cluster was
    /// created under another root.
    #[error(
        "mismatched root seed: it derives cluster id {derived}, the cluster's is {locked}; pass the seed the cluster was created with by `--seed`"
    )]
    Root {
        /// The cluster id the membership names.
        locked: Id<Cluster>,
        /// The cluster id the root given derives.
        derived: Id<Cluster>,
    },
    /// A key or a seal failed in `identity`.
    #[error(transparent)]
    Identity(#[from] identity::Error),
    /// `protocol` refused the hosts the roles name, or a managed file's path.
    #[error(transparent)]
    Topology(#[from] protocol::Error),
}

impl Error {
    /// Returns the refusal `statement` is, in [`Error::Declared`].
    pub(crate) fn declared(statement: impl Into<String>) -> Self {
        Error::Declared(statement.into())
    }

    /// Returns the refusal `found` is, in [`Error::Value`].
    pub(crate) fn value(expected: &'static str, found: impl Into<String>) -> Self {
        Error::Value {
            expected,
            found: found.into(),
        }
    }
}
