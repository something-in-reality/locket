//! The TLS providers of every connection locket makes: [`provider`] over TCP, with [`client`] its
//! client configuration, [`quic_provider`] for iroh's endpoints, and [`install`], which makes
//! [`provider`] rustls's process default for the dependencies that build their own TLS.

use std::sync::Arc;

use rustls::crypto::CryptoProvider;
use rustls::crypto::aws_lc_rs::{self, kx_group};
use rustls::{ClientConfig, RootCertStore};

/// Returns the TLS provider of every connection locket makes and accepts over TCP: the gateway's
/// HTTPS and ACME, the providers' APIs and the bucket's.
///
/// Its key exchange offers X25519MLKEM768, the hybrid of X25519 and ML-KEM-768, first, then
/// X25519 alone, which a peer without the hybrid falls back to.
#[must_use]
#[expect(
    clippy::disallowed_methods,
    reason = "the one construction of the tree's provider"
)]
pub fn provider() -> Arc<CryptoProvider> {
    Arc::new(CryptoProvider {
        kx_groups: vec![kx_group::X25519MLKEM768, kx_group::X25519],
        ..aws_lc_rs::default_provider()
    })
}

/// Returns the configuration of a TLS client over TCP: [`provider`] with rustls's default protocol
/// versions, trusting `roots`, without a client certificate.
#[must_use]
pub fn client(roots: RootCertStore) -> ClientConfig {
    ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .expect("the provider supports rustls's default protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth()
}

/// Returns the TLS provider of iroh's endpoints, their QUIC and their relay connections:
/// [`provider`] with X25519 alone as its key exchange.
///
/// A ClientHello with X25519's key share fits one QUIC Initial datagram. One with
/// X25519MLKEM768's spans two, and a handshake a host fails on the second, as on an ALPN it does
/// not serve, ends in no answer: noq-proto sends no CONNECTION_CLOSE on a path it has not
/// validated, and the dialer waits out its idle timeout, 30 s.
#[must_use]
pub fn quic_provider() -> Arc<CryptoProvider> {
    Arc::new(CryptoProvider {
        kx_groups: vec![kx_group::X25519],
        ..Arc::unwrap_or_clone(provider())
    })
}

/// Installs [`provider`] as rustls's process default, which the dependencies that build their own
/// TLS take: the Google SDK's clients and its key signing, octocrab's client, and reqwest's
/// default client. `locket`'s main installs it first.
#[expect(
    clippy::disallowed_methods,
    reason = "the one install of the process default"
)]
pub fn install() {
    // A provider installed before is this one: the install has happened.
    let _ = Arc::unwrap_or_clone(provider()).install_default();
}

#[cfg(test)]
mod tests {
    use rustls::NamedGroup;

    use super::*;

    /// Returns the key exchange groups `provider` offers, in order.
    fn groups(provider: &CryptoProvider) -> Vec<NamedGroup> {
        provider
            .kx_groups
            .iter()
            .map(|group| group.name())
            .collect()
    }

    // Over TCP the hybrid is offered first, and X25519 alone after it; iroh's QUIC offers X25519
    // alone.
    #[test]
    fn tcp_offers_the_hybrid_first_and_quic_x25519_alone() {
        assert_eq!(
            groups(&provider()),
            [NamedGroup::X25519MLKEM768, NamedGroup::X25519]
        );
        assert_eq!(groups(&quic_provider()), [NamedGroup::X25519]);
    }
}
