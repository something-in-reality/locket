//! The private keys `reverse-proxy` derives from its seed, the setting
//! [`KEY`](locket::schema::setting::KEY): each name's certificate's, and each ACME directory's
//! account's.

use locket::schema::identity::{Component, Seed};
use p256::ecdsa::SigningKey;
use p256::pkcs8::EncodePrivateKey as _;
use rustls::pki_types::PrivatePkcs8KeyDer;

/// The BLAKE3 `derive_key` context of a name's certificate's key.
const CERTIFICATE: &str = "locket 2026-12-08 reverse-proxy certificate key";

/// The BLAKE3 `derive_key` context of an ACME account's key.
const ACCOUNT: &str = "locket 2026-12-08 reverse-proxy account key";

/// Returns the private key of the certificate of the DNS name `name`.
pub(crate) fn certificate(seed: &Seed<Component>, name: &str) -> PrivatePkcs8KeyDer<'static> {
    derive(seed, CERTIFICATE, name)
}

/// Returns the private key of the account at the ACME directory `directory`.
pub(crate) fn account(seed: &Seed<Component>, directory: &str) -> PrivatePkcs8KeyDer<'static> {
    derive(seed, ACCOUNT, directory)
}

/// Returns the P-256 key whose secret scalar is the first of the seed's derivations under
/// `context` of `name` and a round byte, from 0, that is a scalar of the curve, nonzero and below
/// its order.
fn derive(
    seed: &Seed<Component>,
    context: &'static str,
    name: &str,
) -> PrivatePkcs8KeyDer<'static> {
    let signing = (0..=u8::MAX)
        .find_map(|round| {
            let derived = seed.derive(context, &[name.as_bytes(), &[round]]);
            SigningKey::from_slice(derived.as_slice()).ok()
        })
        .expect("one of 256 derivations is a scalar of the curve");
    let document = signing
        .to_pkcs8_der()
        .expect("a P-256 key encodes as PKCS #8");
    PrivatePkcs8KeyDer::from(document.as_bytes().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed(byte: u8) -> Seed<Component> {
        format!("{byte:02x}").repeat(32).parse().expect("a seed")
    }

    #[test]
    fn a_key_derives_by_name_and_purpose() {
        let seed = seed(7);
        let name = certificate(&seed, "example.org");
        assert_eq!(
            name.secret_pkcs8_der(),
            certificate(&seed, "example.org").secret_pkcs8_der()
        );
        assert_ne!(
            name.secret_pkcs8_der(),
            certificate(&seed, "other.example.org").secret_pkcs8_der()
        );
        assert_ne!(
            name.secret_pkcs8_der(),
            account(&seed, "example.org").secret_pkcs8_der()
        );
    }

    #[test]
    fn another_seed_derives_another() {
        let one = certificate(&seed(1), "example.org");
        assert_ne!(
            one.secret_pkcs8_der(),
            certificate(&seed(2), "example.org").secret_pkcs8_der()
        );
    }

    #[test]
    fn a_derived_key_is_one_rcgen_and_rustls_take() {
        let der = certificate(&seed(3), "example.org");
        rcgen::KeyPair::try_from(&der).expect("rcgen takes it");
        let loaded = crate::tls::provider()
            .key_provider
            .load_private_key(der.into());
        assert!(loaded.is_ok());
    }
}
