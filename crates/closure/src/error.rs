//! The crate's error: the blob store refusing, a provider unreachable or failing to serve a
//! closure's blobs, a list of providers without one to dial, nix's daemon refusing a path, and a
//! closure departing from its layout.

use identity::EndpointId;
use iroh::endpoint::ConnectError;
use iroh_blobs::get::GetError;

use crate::closure::Closure;

/// The result of a `closure` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `closure` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The blob store refused.
    #[error(transparent)]
    Object(#[from] object::Error),
    /// A provider of a closure was unreachable.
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
    /// A closure has no provider to stream from: the list is empty or names only the caller's
    /// own endpoint.
    #[error("expected a provider of closure {closure} besides this endpoint, found none")]
    NoProvider {
        /// The closure.
        closure: Closure,
    },
    /// nix refused.
    #[error(transparent)]
    Nix(#[from] nix::Error),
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
}

impl From<iroh_blobs::api::RequestError> for Error {
    fn from(error: iroh_blobs::api::RequestError) -> Self {
        Error::Object(error.into())
    }
}

impl From<iroh_blobs::api::ExportBaoError> for Error {
    fn from(error: iroh_blobs::api::ExportBaoError) -> Self {
        Error::Object(error.into())
    }
}
