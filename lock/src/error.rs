//! The crate's one refusal.

use std::path::PathBuf;

use protocol::Hash;

/// The result of a `lock` verb.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `lock` refuses: a value the grammar does not spell, a declaration
/// whose relations do not hold, a committed lock the tree does not author, a
/// blob that moved, and a remote that did not answer.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A file did not read.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The text is not the grammar's spelling of a value.
    ///
    /// Every [`FromStr`](std::str::FromStr) and [`TryFrom`] the crate
    /// publishes refuses here, so a parse names what it wanted and what it
    /// was given.
    #[error("expected {expected}, found `{found}`")]
    Value {
        /// What the grammar spells at this position.
        expected: &'static str,
        /// The text that was offered.
        found: String,
    },
    /// The declaration, its tree or the committed lock states what the
    /// grammar's relations forbid.
    ///
    /// The relations a type cannot hold alone: a service naming a host that
    /// is not declared, a selection no root carries, a destination two
    /// sources claim. Nothing branches on which one, so the refusal is the
    /// sentence and the variant adds nothing to it.
    #[error("{0}")]
    Declared(String),
    /// The committed lock is not the one this declaration and tree author.
    #[error("{} is not the lock this declaration and tree author", path.display())]
    Verify {
        /// Where the committed lock is.
        path: PathBuf,
    },
    /// The blob committed at an address does not hash to it.
    #[error("expected the blob at {} to hash to {expected}, found {found}", path.display())]
    Blob {
        /// Where the blob is committed.
        path: PathBuf,
        /// The address the lock records.
        expected: Hash,
        /// The address the bytes hash to.
        found: Hash,
    },
    /// The remote did not answer for the refs or the revision asked of it.
    #[error("expected a git repository this host may read at {url}, found none")]
    Remote {
        /// The url, as the declaration wrote it.
        url: String,
        /// What the transport, the handshake or the listing failed with.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// A document is not TOML, or not this grammar's.
    #[error("parsing {}", path.display())]
    Toml {
        /// The document that was parsed.
        path: PathBuf,
        /// Where the grammar was left.
        source: toml::de::Error,
    },
    /// A value of the lock does not render as a TOML value.
    #[error("rendering the lock")]
    Render(#[from] toml::ser::Error),
    /// A document did not render as, or parse from, JSON.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// A name is no name.
    #[error(transparent)]
    Identity(#[from] identity::Error),
    /// A content address or a revision is not the one spelling of it.
    #[error(transparent)]
    Protocol(#[from] protocol::Error),
    /// The fetcher is nix, and the run did not answer.
    #[error(transparent)]
    Nix(#[from] belmont_nix::Error),
}

impl Error {
    /// Returns the refusal `statement` is, in [`Error::Declared`].
    pub(crate) fn declared(statement: impl Into<String>) -> Self {
        Error::Declared(statement.into())
    }
}
