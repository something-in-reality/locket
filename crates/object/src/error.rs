//! The crate's error: the blob store failing, a provider failing to serve or report a closure, a
//! closure departing from its layout, nix's daemon refusing a path, a list of providers without
//! one to dial, and a disk without room for a closure.

use identity::EndpointId;
use iroh::endpoint::ConnectError;
use iroh_blobs::get::GetError;

use crate::closure::Closure;

/// The result of an `object` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `object` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The blob store failed.
    #[error(transparent)]
    Store(#[from] iroh_blobs::api::Error),
    /// A provider of closures was unreachable.
    #[error("connecting to {provider}")]
    Connect {
        /// The provider.
        provider: EndpointId,
        /// What the connection refused.
        source: ConnectError,
    },
    /// A provider failed to serve a closure's blobs.
    #[error("expected {provider} to serve closure {closure}")]
    Fetch {
        /// The closure.
        closure: Closure,
        /// The provider.
        provider: EndpointId,
        /// What the transfer refused.
        source: Box<GetError>,
    },
    /// A peer's observation of a closure's blob failed before the peer held it whole.
    #[error("observing closure {closure} on {provider}")]
    Observe {
        /// The closure.
        closure: Closure,
        /// The peer.
        provider: EndpointId,
        /// What the observation refused.
        source: std::io::Error,
    },
    /// A closure's metadata fails to decode.
    #[error("reading the metadata of closure {closure}")]
    Metadata {
        /// The closure.
        closure: Closure,
        /// What the decoding refused.
        source: Box<identity::Error>,
    },
    /// A closure departs from its layout: its metadata, then one NAR per path.
    #[error("expected closure {closure} to hold its metadata and one NAR per path, found {found}")]
    Layout {
        /// The closure.
        closure: Closure,
        /// What it holds.
        found: String,
    },
    /// nix refused.
    #[error(transparent)]
    Nix(#[from] nix::Error),
    /// A closure the caller lacks has no provider to dial: the list is empty or names only the
    /// caller's own endpoint.
    #[error("expected a provider of closure {closure} besides this endpoint, found none")]
    NoProvider {
        /// The closure.
        closure: Closure,
    },
    /// The disk lacks room for a closure, so the fetch is refused.
    #[cfg(feature = "server")]
    #[error(
        "expected room for closure {closure}, {needed} bytes, found {available} bytes free; free \
         space on the blob store's disk"
    )]
    Full {
        /// The closure.
        closure: Closure,
        /// The bytes the fetch writes.
        needed: u64,
        /// The bytes free on the disk.
        available: u64,
    },
    /// The free space of the blob store's disk failed to read.
    #[cfg(feature = "server")]
    #[error("reading the free space of {}", path.display())]
    Disk {
        /// The blob store's directory.
        path: std::path::PathBuf,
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
