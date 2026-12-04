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
    #[error("failed to connect to `{provider}`")]
    Connect {
        /// The provider.
        provider: EndpointId,
        /// What the connection refused.
        source: ConnectError,
    },
    /// A provider failed to serve a closure's blobs.
    #[error("failed to fetch build `{closure}` from `{provider}`")]
    Fetch {
        /// The closure.
        closure: Closure,
        /// The provider.
        provider: EndpointId,
        /// What the transfer refused.
        source: Box<GetError>,
    },
    /// No provider served a closure: each failed, the last with `source`.
    #[error("no provider served build `{closure}`")]
    Unserved {
        /// The closure.
        closure: Closure,
        /// The last provider's failure.
        source: Box<Error>,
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
    /// object host holds its closures. A wrong closure, whose blob fails verification or which
    /// departs from its layout, is not. The blob store's and nix's failures are as
    /// [`object::Error::is_transient`] and [`nix::Error::is_transient`] say.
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
            Error::Unserved { source, .. } => source.is_transient(),
            Error::Object(error) => error.is_transient(),
            Error::Nix(error) => error.is_transient(),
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

#[cfg(test)]
mod tests {
    use iroh_blobs::{Hash, HashAndFormat};

    use super::*;

    // The blob store's and nix's failures are classified where they are defined: a disk without
    // room and a refusal stand, a broken connection to the daemon is retried.
    #[test]
    fn classification_delegates_to_the_source() {
        let full = object::Error::Full {
            content: HashAndFormat::raw(Hash::new(b"closure")),
            needed: 2,
            available: 1,
        };
        assert!(!Error::Object(full).is_transient());
        let refused = nix::Error::Refused {
            message: String::from("path is not valid"),
        };
        assert!(!Error::Nix(refused).is_transient());
        let lost = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
        assert!(Error::Nix(nix::Error::Daemon(lost)).is_transient());
    }
}
