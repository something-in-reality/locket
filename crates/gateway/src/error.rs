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
    /// A route or a listener names a host the gateway has no id of.
    #[error("unknown host `{host}`")]
    Host {
        /// The host's name.
        host: identity::Name,
    },
}

impl Error {
    /// Returns whether the same start may succeed later: never, since its configuration stays.
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Domain { .. } | Error::Host { .. } => false,
        }
    }
}
