//! The crate's error: a declaration that breaks its grammar or its relations, resolutions that
//! leave it uncovered, a commit the builder refuses, a remote that refuses, and the failures of the
//! tools underneath.

use std::path::PathBuf;
use std::time::Duration;

use gix::ObjectId;
use identity::{Cluster, Id};

/// The result of a `lock` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `lock` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A file failed to read or write.
    #[error(transparent)]
    Io(#[from] std::io::Error),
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
    /// The declaration or its tree states what the grammar's relations forbid: a role naming an
    /// undeclared host, a selection no root holds, a destination two sources claim.
    #[error("{0}")]
    Declared(String),
    /// `cluster.lock` declares a version newer than this crate reads.
    #[error("expected cluster.lock of version {latest} or older, found version {found}")]
    Version {
        /// The version the lock declares.
        found: u32,
        /// The latest version this crate reads.
        latest: u32,
    },
    /// The resolutions fail to cover the declaration: an id, a sealed copy or the nixpkgs pin is
    /// missing, stale or unreadable.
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
    /// A key, a seal or a signature failed in `identity`.
    #[error(transparent)]
    Identity(#[from] identity::Error),
    /// A git operation failed in gix.
    #[error(transparent)]
    Git(#[from] gix::Error),
    /// The remote's server presented a host key other than the one `cluster.toml` pins.
    #[error(
        "expected {url} to present the host key `{pinned}`, which cluster.toml's `host-key` pins, found `{found}`; when the host has rotated its key, update `host-key` from its published known_hosts line"
    )]
    HostKey {
        /// The remote's url.
        url: String,
        /// The pinned host key, in OpenSSH's form.
        pinned: String,
        /// The host key the server presented, in OpenSSH's form.
        found: String,
    },
    /// The SSH session to a remote failed.
    #[error("connecting to {url} over SSH")]
    Ssh {
        /// The remote's url.
        url: String,
        /// What russh refused.
        source: russh::Error,
    },
    /// The remote refused the key: the root's key to push, a read key to fetch.
    #[error(
        "expected {url} to accept the key `{key}`, found it refused; register the key with `belmont seed keys`"
    )]
    Authentication {
        /// The remote's url.
        url: String,
        /// The key offered, in OpenSSH's form.
        key: String,
    },
    /// The exchange with the remote's git program failed: what the remote wrote to standard error,
    /// and the failure on this side when there is one.
    #[error(
        "expected `{command}` on {url} to complete, found it failing; the remote wrote {stderr}"
    )]
    Remote {
        /// The remote's url.
        url: String,
        /// The command the session ran.
        command: String,
        /// What the remote wrote to standard error, and its exit status.
        stderr: String,
        /// The failure on this side, when the exchange broke off.
        #[source]
        source: Option<gix::Error>,
    },
    /// The exchange with a remote outlasted its deadline.
    #[error(
        "expected the exchange with {url} to complete within {} seconds, found it still running",
        deadline.as_secs()
    )]
    Timeout {
        /// The remote's url.
        url: String,
        /// How long the exchange may take.
        deadline: Duration,
    },
    /// The remote holds no such branch.
    #[error("expected {url} to hold `{reference}`, found none")]
    Missing {
        /// The remote's url.
        url: String,
        /// The branch asked for.
        reference: String,
    },
    /// The commit is unsigned.
    #[error("expected commit {commit} signed by the root, found it unsigned")]
    Unsigned {
        /// The commit.
        commit: ObjectId,
    },
    /// The commit's signature fails to verify as the root's over the commit's own bytes.
    #[error("expected commit {commit} signed by the root, found a signature that does not verify")]
    Signature {
        /// The commit.
        commit: ObjectId,
        /// What the verification refused.
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The head fails to descend from the base revision: a rollback or a rewritten history.
    #[error(
        "expected {head} to descend from {base}, the revision last deployed, found it does not"
    )]
    Ancestry {
        /// The head offered.
        head: ObjectId,
        /// The revision it must descend from.
        base: ObjectId,
    },
    /// A commit needs a branch, and HEAD names none.
    #[error("expected HEAD on a branch, found it detached; check out a branch")]
    Detached,
    /// A push needs a commit, and HEAD's branch holds none.
    #[error("expected a commit on {branch}, found the branch unborn; commit first")]
    Unborn {
        /// HEAD's branch.
        branch: String,
    },
    /// A commit needs an author identity, and git's configuration names none.
    #[error(
        "expected an author identity, user.name and user.email, in git's configuration, found none; set them with `git config`"
    )]
    Author,
    /// Sealing an intake needs a working tree, and the repository is bare.
    #[error("expected a working tree, found the bare repository {}", path.display())]
    Bare {
        /// The repository.
        path: PathBuf,
    },
    /// The remote's branch moved past what this repository holds.
    #[error(
        "expected {reference} on {url} at an ancestor of {local}, found {remote}; pull it first"
    )]
    Diverged {
        /// The remote's url.
        url: String,
        /// The branch pushed.
        reference: String,
        /// The remote's tip.
        remote: ObjectId,
        /// The tip pushed.
        local: ObjectId,
    },
    /// The remote refused the reference update.
    #[error("expected {url} to update {reference}, found it refused: {reason}")]
    Rejected {
        /// The remote's url.
        url: String,
        /// The branch pushed.
        reference: String,
        /// The remote's reason.
        reason: String,
    },
    /// nix failed to resolve a pin.
    #[error(transparent)]
    Nix(#[from] belmont_nix::Error),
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

/// Converts gix's `Exn` failures into `gix::Error`, which implements `std::error::Error`.
impl<E: std::error::Error + Send + Sync + 'static> From<gix::Exn<E>> for Error {
    fn from(exn: gix::Exn<E>) -> Self {
        Error::Git(gix::Error::from(exn))
    }
}
