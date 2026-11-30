//! The crate's error: a declaration that breaks its grammar or its relations, a `cluster.lock`
//! that refuses it, and the failures of the tools underneath.

use std::path::PathBuf;

use identity::{Cluster, Id, Name, RelayUrl};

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
    /// A provider account, or a host's instance, breaks its grammar or its relations.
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
    #[error("expected a host `{host}` in cluster `{cluster}`, found none")]
    UnknownHost {
        /// The cluster.
        cluster: Name,
        /// The host asked for.
        host: Name,
    },
    /// `cluster.lock` declares a version other than the one this crate reads.
    #[error(
        "expected cluster.lock of version {expected}, found version {found}; remove it to write it \
         again"
    )]
    Version {
        /// The version the lock declares.
        found: u32,
        /// The version this crate reads.
        expected: u32,
    },
    /// A sealed file fails to decode.
    #[error("reading the sealed file {}", path.display())]
    Sealed {
        /// The file.
        path: PathBuf,
        /// What the decoding refused.
        source: identity::Error,
    },
    /// `[roles] log` names another host than the one `cluster.lock` pins for the log.
    #[error(
        "expected [roles] log to name {pinned}, the log's host cluster.lock pins, found \
         `{declared}`; moving the log to another host is not built"
    )]
    LogMoved {
        /// The host `cluster.lock` pins, by name, or by id when the declaration names it no more.
        pinned: String,
        /// The host `[roles] log` names.
        declared: Name,
    },
    /// `[cluster] relay` names another relay than the one `cluster.lock` pins, or one where it
    /// pins none, or none where it pins one.
    #[error(
        "expected [cluster] relay to be {}, as cluster.lock pins it and each imaged host's \
         credential holds it, found {}; moving the relay is not built",
        stated(.pinned, "absent"),
        stated(.declared, "none")
    )]
    RelayMoved {
        /// The relay `cluster.lock` pins.
        pinned: Option<RelayUrl>,
        /// The relay `[cluster] relay` names.
        declared: Option<RelayUrl>,
    },
    /// The root given derives another cluster id than `cluster.lock` records: the file was
    /// written under another root.
    #[error(
        "expected the root that derives cluster id {locked}, as cluster.lock records, found one that derives {derived}; pass the seed of the root cluster.lock was written under, or delete cluster.lock to re-key the cluster under this root"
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
    /// `protocol` refused the hosts the roles name, or a managed file's path.
    #[error(transparent)]
    Topology(#[from] protocol::Error),
}

/// Returns `relay` as a refusal states it: the URL, or `absent` when there is none.
fn stated(relay: &Option<RelayUrl>, absent: &str) -> String {
    relay
        .as_ref()
        .map_or_else(|| absent.to_owned(), |relay| format!("`{relay}`"))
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
