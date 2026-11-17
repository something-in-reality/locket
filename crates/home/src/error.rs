//! The crate's error: a file a home holds failing to read or write, the docs store, the blob
//! store, a fetch from the peers, the file watcher, a version's encoding, and an endpoint outside
//! the peers.

use std::error::Error as StdError;
use std::path::PathBuf;

use iroh::EndpointId;
use iroh_blobs::Hash;

/// The result of a `home` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `home` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A file or directory of a home, or the state directory, failed to read or write.
    #[error("accessing {path}")]
    Io {
        /// The path.
        path: PathBuf,
        /// What the filesystem refused.
        source: std::io::Error,
    },
    /// The docs store failed.
    #[error("expected the docs store to answer")]
    Docs(#[source] Box<dyn StdError + Send + Sync>),
    /// The blob store failed.
    #[error(transparent)]
    Store(#[from] iroh_blobs::api::Error),
    /// No peer served a blob.
    #[error("expected a peer to serve {hash}")]
    Fetch {
        /// The blob.
        hash: Hash,
        /// What the last peer refused.
        source: Box<dyn StdError + Send + Sync>,
    },
    /// A blob an entry names is too large to be a version.
    #[error("expected {hash} to be a version")]
    NotVersion {
        /// The blob.
        hash: Hash,
    },
    /// The file watcher failed.
    #[error("watching the home")]
    Watch(#[from] notify_debouncer_full::notify::Error),
    /// A blob an entry names failed to decode as a version.
    #[error(transparent)]
    Version(#[from] identity::Error),
    /// An endpoint outside every home's peers connected.
    #[error("expected one of the homes' peers, found {endpoint}")]
    Refused {
        /// The endpoint.
        endpoint: EndpointId,
    },
}

impl Error {
    /// Returns the error of `source` accessing `path`.
    pub(crate) fn io(path: impl Into<PathBuf>) -> impl FnOnce(std::io::Error) -> Error {
        let path = path.into();
        move |source| Error::Io { path, source }
    }
}

impl From<anyhow::Error> for Error {
    fn from(error: anyhow::Error) -> Error {
        Error::Docs(error.into())
    }
}

impl From<irpc::Error> for Error {
    fn from(error: irpc::Error) -> Error {
        Error::Store(error.into())
    }
}

impl From<iroh_blobs::api::RequestError> for Error {
    fn from(error: iroh_blobs::api::RequestError) -> Error {
        Error::Store(error.into())
    }
}

impl From<iroh_blobs::api::ExportBaoError> for Error {
    fn from(error: iroh_blobs::api::ExportBaoError) -> Error {
        Error::Store(error.into())
    }
}
