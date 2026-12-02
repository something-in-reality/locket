//! The crate's [`Error`].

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
    /// A closure has no provider other than the caller.
    #[error("no provider for build `{closure}` besides this endpoint")]
    NoProvider {
        /// The closure.
        closure: Closure,
    },
    /// A nix error.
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
    /// A closure's hash sequence is not its metadata followed by one NAR per path.
    #[error("invalid build `{closure}`: expected its metadata and one NAR per path, found {found}")]
    Layout {
        /// The closure.
        closure: Closure,
        /// What it holds.
        found: String,
    },
}

impl Error {
    /// Returns whether the operation may succeed if retried as it is.
    ///
    /// A failure to reach or transfer a closure is transient: a `Declaration` lands before an
    /// object host holds its closures. A refusal, by the blob store or nix, and a wrong closure,
    /// whose blob fails verification or which departs from its layout, are not.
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
