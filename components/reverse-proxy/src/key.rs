//! The private keys of `reverse-proxy`, from its seed, the setting
//! [`KEY`](locket::schema::setting::KEY): its certificates', its own P-256 key; and each ACME
//! directory's account's, which differs from it, as an ACME server refuses a certificate of the
//! account's key.

use locket::schema::identity::{Component, Seed};
use p256::ecdsa::SigningKey;
use p256::pkcs8::EncodePrivateKey as _;
use rustls::pki_types::PrivatePkcs8KeyDer;

/// The BLAKE3 `derive_key` context of an ACME account's key.
const ACCOUNT: &str = "locket 2026-12-08 reverse-proxy account key";

/// Returns the private key of each of its certificates: its seed's P-256 key.
pub(crate) fn certificate(seed: &Seed<Component>) -> PrivatePkcs8KeyDer<'static> {
    pkcs8(&seed.p256_key())
}

/// Returns the private key of the account at the ACME directory `directory`: the P-256 key whose
/// secret scalar is the first of the seed's derivations of `directory` and a round byte, from 0,
/// that is a scalar of the curve, nonzero and below its order.
pub(crate) fn account(seed: &Seed<Component>, directory: &str) -> PrivatePkcs8KeyDer<'static> {
    let signing = (0..=u8::MAX)
        .find_map(|round| {
            let derived = seed.derive(ACCOUNT, &[directory.as_bytes(), &[round]]);
            SigningKey::from_slice(derived.as_slice()).ok()
        })
        .expect("one of 256 derivations is a scalar of the curve");
    pkcs8(&signing)
}

/// Returns `key` as PKCS #8.
fn pkcs8(key: &SigningKey) -> PrivatePkcs8KeyDer<'static> {
    let document = key.to_pkcs8_der().expect("a P-256 key encodes as PKCS #8");
    PrivatePkcs8KeyDer::from(document.as_bytes().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed(byte: u8) -> Seed<Component> {
        format!("{byte:02x}").repeat(32).parse().expect("a seed")
    }

    // A certificate's key is the seed's own; an account's differs from it and by its directory.
    #[test]
    fn a_certificate_s_key_is_the_seed_s_and_an_account_s_differs() {
        let seed = seed(7);
        let certificate = certificate(&seed);
        assert_eq!(
            certificate.secret_pkcs8_der(),
            pkcs8(&seed.p256_key()).secret_pkcs8_der()
        );
        let account = account(&seed, "https://acme.example/directory");
        assert_ne!(certificate.secret_pkcs8_der(), account.secret_pkcs8_der());
        assert_ne!(
            account.secret_pkcs8_der(),
            super::account(&seed, "https://other.example/directory").secret_pkcs8_der()
        );
    }

    #[test]
    fn a_key_is_one_rcgen_and_rustls_take() {
        let der = certificate(&seed(3));
        rcgen::KeyPair::try_from(&der).expect("rcgen takes it");
        let loaded = crate::tls::provider()
            .key_provider
            .load_private_key(der.into());
        assert!(loaded.is_ok());
    }
}
