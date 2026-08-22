//! The crate's one refusal: the store, the peers it pulls from, and the
//! records it folds.

use iroh_blobs::Hash;

/// The result of an `object` verb.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `object` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The blob store did not answer.
    #[error(transparent)]
    Blobs(#[from] iroh_blobs::api::Error),
    /// No object host served what the fold says must be here.
    ///
    /// The downloader tries every peer in turn, so this is the last one's
    /// failure standing for all of them: a dial that did not land, or a fetch
    /// that did not finish.
    #[error("no object host served {content}")]
    Download {
        /// The blob or hash sequence that was asked for.
        content: Hash,
        /// What the last attempt failed with.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The topology names no other object host to reach.
    #[error("expected another object host in the topology, found none")]
    Peers,
    /// The log describes a state this host cannot sweep on: a mark the rooting
    /// deploys leave short of its fixpoint.
    #[error("{0}")]
    Record(String),
    /// nix did not run, ran and refused, or printed something this host does
    /// not read.
    #[error(transparent)]
    Nix(#[from] belmont_nix::Error),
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

    /// Returns the refusal a fetch of `content` that no peer served is.
    pub(crate) fn download<E>(content: Hash) -> impl FnOnce(E) -> Self
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        move |source| Error::Download {
            content,
            source: Box::new(source),
        }
    }
}
