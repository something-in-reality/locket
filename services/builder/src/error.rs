//! The crate's one refusal, and the one branch belmont makes on an error:
//! transient or permanent.

use identity::Name;
use protocol::Rev;

/// The result of a `builder` verb.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What the builder refuses.
///
/// [`Error::Fetch`] is paced differently from everything else. A fetch reaches
/// the network, nix and a store write, so a failure there says nothing about
/// the declaration and the next tick fetches again. Every other refusal of a
/// revision is permanent: it is recorded once and heals when the repo moves.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The revision's tree was not fetched.
    ///
    /// The source is the edge's own: the edge is a seam, and what did not
    /// answer behind it is whatever that implementation reaches.
    #[error("the revision's tree was not fetched")]
    Fetch(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The revision's declaration does not verify.
    #[error("the revision's declaration does not answer for this cluster")]
    Declaration(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The revision declares no cluster this builder serves.
    #[error("expected a cluster `{cluster}` at {rev}, found none")]
    Cluster {
        /// The cluster this builder's credential names.
        cluster: Name,
        /// The revision that was fetched.
        rev: Rev,
    },
    /// The fold and its publisher are one connection.
    ///
    /// One connection serialises every exchange on it, so a shared handle
    /// would stall the fold's tail behind every publish.
    #[error("expected two connections, found one")]
    Connection,
    /// The lock does not answer for a host of the pass.
    #[error(transparent)]
    Lock(#[from] lock::Error),
    /// The log did not answer.
    #[error(transparent)]
    Log(#[from] belmont_log::Error),
    /// nix did not produce a generation.
    #[error(transparent)]
    Build(#[from] build::Error),
    /// The store did not take the closure.
    #[error(transparent)]
    Object(#[from] object::Error),
    /// A build root did not read or write.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// nix realised a path that is no store path.
    #[error(transparent)]
    Protocol(#[from] protocol::Error),
}
