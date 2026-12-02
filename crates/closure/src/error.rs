//! The crate's error: the blob store refusing, a provider unreachable or failing to serve a
//! closure's blobs, a list of providers without one to dial, nix's daemon refusing a path, and a
//! closure departing from its layout.

use identity::EndpointId;
use iroh::endpoint::ConnectError;
use iroh_blobs::get::GetError;
use iroh_blobs::get::fsm::DecodeError;
use protocol::Closure;

/// The result of a `closure` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `closure` refuses.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The blob store refused.
    #[error(transparent)]
    Object(#[from] object::Error),
    /// A provider of a closure was unreachable.
    #[error("failed to connect to {provider}")]
    Connect {
        /// The provider.
        provider: EndpointId,
        /// What the connection refused.
        source: ConnectError,
    },
    /// A provider failed to serve a closure's blobs.
    #[error("failed to fetch build `{closure}` from {provider}")]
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
    #[error("no provider for build `{closure}` besides this endpoint")]
    NoProvider {
        /// The closure.
        closure: Closure,
    },
    /// nix refused.
    #[error(transparent)]
    Nix(#[from] nix::Error),
    /// A closure's metadata fails to decode.
    #[error("failed to read the metadata of build `{closure}`")]
    Metadata {
        /// The closure.
        closure: Closure,
        /// What the decoding refused.
        source: Box<identity::Error>,
    },
    /// A closure departs from its layout: its metadata, then one NAR per path.
    #[error("invalid build `{closure}`: expected its metadata and one NAR per path, found {found}")]
    Layout {
        /// The closure.
        closure: Closure,
        /// What it holds.
        found: String,
    },
}

impl Error {
    /// Returns whether the operation that failed is worth trying again as it is: whether the
    /// closure may be there later. A `Declaration` lands before an object host holds the closures
    /// it names, as the store pulls, so a closure not there yet is no failure: a provider
    /// unreachable or none named, a provider that does not hold a blob or whose stream ends, a
    /// NAR whose source fails mid-stream, and the nix daemon's connection failing are transient.
    /// A blob that fails its BLAKE3 verification, a closure that departs from its layout, a store
    /// that refused and a path the nix daemon refused are not.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Connect { .. } | Error::NoProvider { .. } => true,
            Error::Fetch { source, .. } => !matches!(
                **source,
                GetError::Decode {
                    source: DecodeError::ParentHashMismatch { .. }
                        | DecodeError::LeafHashMismatch { .. },
                    ..
                }
            ),
            Error::Metadata { .. } | Error::Layout { .. } => false,
            Error::Object(error) => !matches!(error, object::Error::Store(_)),
            Error::Nix(error) => !matches!(error, nix::Error::Refused { .. }),
        }
    }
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
