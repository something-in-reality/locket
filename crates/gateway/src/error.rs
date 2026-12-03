//! What starting a gateway refuses.

/// The result of an operation of this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What starting a gateway refuses.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A route's domain is no DNS name a certificate names.
    #[error("invalid domain `{domain}`")]
    Domain {
        /// The domain.
        domain: String,
        /// What rustls refused.
        #[source]
        source: rustls::pki_types::InvalidDnsNameError,
    },
}

impl Error {
    /// Returns whether the same start may succeed later: never, since a domain stays invalid.
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Domain { .. } => false,
        }
    }
}
