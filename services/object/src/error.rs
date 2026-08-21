//! The crate's one refusal: the store, the peers it pulls from, and the
//! records it folds.

use identity::EndpointId;

/// The result of an `object` verb.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `object` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The blob store did not answer.
    #[error(transparent)]
    Blobs(#[from] iroh_blobs::api::Error),
    /// One object host did not serve what was asked of it.
    ///
    /// A dial that did not land, a fetch that did not finish, an observation
    /// that did not answer inside its budget.
    #[error("{} did not serve", id.fmt_short())]
    Peer {
        /// The host that was asked.
        id: EndpointId,
        /// What the exchange failed with.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The topology names no other object host to reach.
    #[error("expected another object host in the topology, found none")]
    Peers,
    /// The log carries a record this host cannot serve from.
    ///
    /// A path info whose store hash is not its store path's, a reference that
    /// names no store path, a mark the rooting deploys leave short of its
    /// fixpoint.
    #[error("{0}")]
    Record(String),
    /// nix ran and refused, or printed something this host does not read.
    #[error("{0}")]
    Nix(String),
    /// A file or a socket did not read or write.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The log did not answer.
    #[error(transparent)]
    Log(#[from] belmont_log::Error),
    /// The way to the log did not reach one.
    ///
    /// [`Dial`](crate::Dial) is a seam the composing binary supplies, so what
    /// did not answer behind it is whatever that binary reaches.
    #[error("the store found no log to fold")]
    Dial(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// A record off the wire does not read.
    #[error(transparent)]
    Protocol(#[from] protocol::Error),
    /// A document did not parse as JSON.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

/// A request the store refused carries the store's own refusal.
impl From<iroh_blobs::api::RequestError> for Error {
    fn from(error: iroh_blobs::api::RequestError) -> Self {
        Error::Blobs(error.into())
    }
}

impl Error {
    /// Returns the refusal `statement` is, in [`Error::Record`].
    pub(crate) fn record(statement: impl Into<String>) -> Self {
        Error::Record(statement.into())
    }

    /// Returns the refusal `statement` is, in [`Error::Nix`].
    pub(crate) fn nix(statement: impl Into<String>) -> Self {
        Error::Nix(statement.into())
    }

    /// Returns the refusal an exchange with `id` is.
    pub(crate) fn peer<E>(id: EndpointId) -> impl FnOnce(E) -> Self
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        move |source| Error::Peer {
            id,
            source: Box::new(source),
        }
    }
}
