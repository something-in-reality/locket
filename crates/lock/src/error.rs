//! The crate's error: a declaration that breaks its grammar or its relations, resolutions that
//! leave it uncovered, a commit the builder refuses, a remote that refuses, and the failures of the
//! tools underneath.

use std::path::PathBuf;
use std::time::Duration;

use gix::ObjectId;
use identity::{Cluster, Id, Name};

use crate::remote::Remote;
use crate::role::Role;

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
    /// `cluster.lock` resolves no id for a host the declaration holds, or for a service it
    /// places on one.
    #[error(
        "expected cluster.lock to resolve an id for {}; run `belmont lock`",
        identified(host, *role)
    )]
    MissingId {
        /// The host.
        host: Name,
        /// The role whose service lacks an id, or `None` for the host's own.
        role: Option<Role>,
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
    /// The resolutions fail to cover the declaration: an id, a service or the nixpkgs pin is
    /// stale.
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
    /// The exchange with a remote failed.
    #[error("exchanging with {remote}")]
    Remote {
        /// The remote.
        remote: Box<Remote>,
        /// How the exchange failed.
        source: RemoteError,
    },
    /// The commit is unsigned.
    #[error("expected commit {commit} signed by the root, found it unsigned")]
    Unsigned {
        /// The commit.
        commit: ObjectId,
    },
    /// The commit's signature is unreadable, or fails to verify as the root's over the commit's
    /// own bytes.
    #[error(
        "expected commit {commit} signed by the root, found a signature that is unreadable or fails to verify"
    )]
    Signature {
        /// The commit.
        commit: ObjectId,
        /// What reading or verifying the signature refused.
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The head descends from somewhere other than the commit last deployed: a rollback or a
    /// rewritten history.
    #[error(
        "expected {head} to descend from {deployed}, the commit last deployed, found a rollback or a rewritten history"
    )]
    Ancestry {
        /// The head offered.
        head: ObjectId,
        /// The commit it must descend from.
        deployed: ObjectId,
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
    /// An intake needs a working tree, and the repository is bare.
    #[error("expected a working tree, found the bare repository {}", path.display())]
    Bare {
        /// The repository.
        path: PathBuf,
    },
    /// nix failed to resolve a pin.
    #[error(transparent)]
    Nix(#[from] nix::Error),
}

/// How an exchange with a remote failed: the session, or git's protocol over it.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RemoteError {
    /// The server presented a host key other than the one `cluster.toml` pins.
    #[error(
        "expected the host key `{pinned}`, which cluster.toml's `host-key` pins, found `{found}`; when the host has rotated its key, update `host-key` from its published known_hosts line"
    )]
    HostKey {
        /// The pinned host key, in OpenSSH's form.
        pinned: String,
        /// The host key the server presented, in OpenSSH's form.
        found: String,
    },
    /// The SSH session failed.
    #[error("connecting over SSH")]
    Ssh(#[source] russh::Error),
    /// The remote refused the key: the root's key to push, a read key to fetch.
    #[error(
        "expected the remote to accept the key `{key}`, found it refused; register the key with `belmont seed keys`"
    )]
    Authentication {
        /// The key offered, in OpenSSH's form.
        key: String,
    },
    /// The remote's git program failed: what it wrote to standard error, and the failure on this
    /// side when there is one.
    #[error("expected `{command}` to complete, found it failing; the remote wrote {stderr}")]
    Exit {
        /// The command the session ran.
        command: String,
        /// What the remote wrote to standard error, and its exit status.
        stderr: String,
        /// The failure on this side, when the exchange broke off.
        #[source]
        source: Option<gix::Error>,
    },
    /// The exchange outlasted its deadline.
    #[error(
        "expected the exchange to complete within {} seconds, found it still running",
        deadline.as_secs()
    )]
    Timeout {
        /// How long the exchange may take.
        deadline: Duration,
    },
    /// The remote holds no such branch or commit.
    #[error("expected the remote to hold `{reference}`, found none")]
    Missing {
        /// The branch or commit asked for.
        reference: String,
    },
    /// The remote's branch moved past what this repository holds.
    #[error("expected {reference} at an ancestor of {local}, found {remote}; pull it first")]
    Diverged {
        /// The branch pushed.
        reference: String,
        /// The remote's tip.
        remote: ObjectId,
        /// The tip pushed.
        local: ObjectId,
    },
    /// The remote refused the reference update.
    #[error("expected the remote to update {reference}, found it refused: {reason}")]
    Rejected {
        /// The branch pushed.
        reference: String,
        /// The remote's reason.
        reason: String,
    },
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

impl RemoteError {
    /// Returns the failure as the exchange with `remote` refuses it.
    pub(crate) fn at(self, remote: &Remote) -> Error {
        Error::Remote {
            remote: Box::new(remote.clone()),
            source: self,
        }
    }
}

/// Converts gix's `Exn` failures into `gix::Error`, which implements `std::error::Error`.
impl<E: std::error::Error + Send + Sync + 'static> From<gix::Exn<E>> for Error {
    fn from(exn: gix::Exn<E>) -> Self {
        Error::Git(gix::Error::from(exn))
    }
}

/// Returns what a missing id identifies: the host, or one of its services.
fn identified(host: &Name, role: Option<Role>) -> String {
    match role {
        Some(role) => format!("the {role} service on `{host}`"),
        None => format!("host `{host}`"),
    }
}
