//! The crate's error: a declaration that breaks its grammar or its relations, resolutions that
//! leave it uncovered, and the failures of the tools underneath.

use std::path::PathBuf;

use identity::{Cluster, Id, Name};

/// The result of a `lock` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `lock` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A file failed to read or write.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The walk of the infra directory failed, or an ignore file failed to parse.
    #[error(transparent)]
    Ignore(#[from] ignore::Error),
    /// A document breaks TOML or its grammar.
    #[error("parsing {}", path.display())]
    Toml {
        /// The document that was parsed.
        path: PathBuf,
        /// Where the grammar was left.
        source: toml::de::Error,
    },
    /// The text breaks the grammar's spelling of a value.
    #[error("expected {expected}, found `{found}`")]
    Value {
        /// What the grammar spells at this position.
        expected: &'static str,
        /// The text that was offered.
        found: String,
    },
    /// The declaration or its tree states what the grammar's relations forbid: a role or an app
    /// naming an undeclared host, a selection no root holds, a destination two sources claim, a
    /// provider without its token.
    #[error("{0}")]
    Declared(String),
    /// The cluster declares no host of this name.
    #[error("expected a host `{host}` in cluster `{cluster}`, found none")]
    UnknownHost {
        /// The cluster.
        cluster: Name,
        /// The host asked for.
        host: Name,
    },
    /// The cluster has no `cluster.lock`.
    #[error("expected the resolutions at {}, found none; run `belmont lock`", path.display())]
    NoLock {
        /// Where the lock belongs.
        path: PathBuf,
    },
    /// `cluster.lock` declares a version newer than this crate reads.
    #[error("expected cluster.lock of version {latest} or older, found version {found}")]
    Version {
        /// The version the lock declares.
        found: u32,
        /// The latest version this crate reads.
        latest: u32,
    },
    /// `cluster.lock` resolves no id for a host the declaration holds.
    #[error("expected cluster.lock to resolve an id for host `{host}`; run `belmont lock`")]
    MissingId {
        /// The host.
        host: Name,
    },
    /// A sealed copy the declaration places is absent.
    #[error("expected a sealed copy at {}, found none; run `belmont lock`", path.display())]
    MissingCopy {
        /// Where the copy belongs.
        path: PathBuf,
    },
    /// A sealed file fails to decode.
    #[error("reading the sealed file {}", path.display())]
    Sealed {
        /// The file.
        path: PathBuf,
        /// What the decoding refused.
        source: identity::Error,
    },
    /// The resolutions fail to cover the declaration: an id or a pin is absent.
    #[error("{0}; run `belmont lock`")]
    Coverage(String),
    /// The root given derives another cluster id than `cluster.lock` records: the cluster was
    /// locked under another root.
    #[error(
        "expected the root that derives cluster id {locked}, as cluster.lock records, found one that derives {derived}; pass the seed of the root the cluster was locked under, or delete cluster.lock to re-key the cluster under this root"
    )]
    Root {
        /// The cluster id `cluster.lock` records.
        locked: Id<Cluster>,
        /// The cluster id the root given derives.
        derived: Id<Cluster>,
    },
    /// A key or a seal failed in `identity`.
    #[error(transparent)]
    Identity(#[from] identity::Error),
    /// The topology refused the hosts its roles or apps name.
    #[error(transparent)]
    Topology(#[from] protocol::Error),
    /// nix failed to resolve a pin.
    #[error(transparent)]
    Nix(#[from] nix::Error),
}

impl Error {
    /// Returns the refusal `statement` is, in [`Error::Declared`].
    pub(crate) fn declared(statement: impl Into<String>) -> Self {
        Error::Declared(statement.into())
    }

    /// Returns the refusal `statement` is, in [`Error::Coverage`].
    pub(crate) fn coverage(statement: impl Into<String>) -> Self {
        Error::Coverage(statement.into())
    }

    /// Returns the refusal `found` is, in [`Error::Value`].
    pub(crate) fn value(expected: &'static str, found: impl Into<String>) -> Self {
        Error::Value {
            expected,
            found: found.into(),
        }
    }
}
