//! The crate's error: the blob store failing, no provider serving content, a peer failing to report it, a
//! tag prefix of other than one segment, a list of providers without one to dial, and a disk
//! without room for content.

use std::path::PathBuf;

use iroh::EndpointId;
use iroh::endpoint::ConnectError;
use iroh_blobs::HashAndFormat;

/// The result of an `object` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `object` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The blob store failed.
    #[error(transparent)]
    Store(#[from] iroh_blobs::api::Error),
    /// A peer was unreachable.
    #[error("connecting to {provider}")]
    Connect {
        /// The peer.
        provider: EndpointId,
        /// What the connection refused.
        source: ConnectError,
    },
    /// No provider sent any of the content: each failed to connect or to begin serving it, as a
    /// provider not yet reachable does.
    #[error("expected a provider to serve {}, found none reachable that held it", content.hash)]
    Unserved {
        /// The content.
        content: HashAndFormat,
    },
    /// No provider served content whole: each was unreachable or failed part way.
    #[error("expected a provider to serve {}", content.hash)]
    Fetch {
        /// The content.
        content: HashAndFormat,
        /// What iroh-blobs' downloader refused.
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// A peer's observation of a blob failed before the peer held it whole.
    #[error("observing {} on {provider}", content.hash)]
    Observe {
        /// The content the blob is of.
        content: HashAndFormat,
        /// The peer.
        provider: EndpointId,
        /// What the observation refused.
        source: std::io::Error,
    },
    /// A tag prefix is other than one segment.
    #[error("expected a tag prefix of one segment, non-empty and without `/`, found `{found}`")]
    Prefix {
        /// The text read as a prefix.
        found: String,
    },
    /// Content the caller lacks has no provider to dial: the list is empty or names only the
    /// caller's own endpoint.
    #[error("expected a provider of {} besides this endpoint, found none", content.hash)]
    NoProvider {
        /// The content.
        content: HashAndFormat,
    },
    /// The disk lacks room for content, so the fetch is refused.
    #[error(
        "expected room for {}, {needed} bytes, found {available} bytes free; free space on the \
         blob store's disk",
        content.hash
    )]
    Full {
        /// The content.
        content: HashAndFormat,
        /// The bytes the fetch writes.
        needed: u64,
        /// The bytes free on the disk.
        available: u64,
    },
    /// The free space of the blob store's disk failed to read.
    #[error("reading the free space of {}", path.display())]
    Disk {
        /// The blob store's directory.
        path: PathBuf,
        /// What the operating system refused.
        source: std::io::Error,
    },
}

impl From<iroh_blobs::api::RequestError> for Error {
    fn from(error: iroh_blobs::api::RequestError) -> Self {
        Error::Store(error.into())
    }
}

impl From<iroh_blobs::api::ExportBaoError> for Error {
    fn from(error: iroh_blobs::api::ExportBaoError) -> Self {
        Error::Store(error.into())
    }
}

impl From<irpc::Error> for Error {
    fn from(error: irpc::Error) -> Self {
        Error::Store(error.into())
    }
}
