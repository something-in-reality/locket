//! The private keys of `reverse-proxy`, each a function of its seed, the setting
//! [`KEY`](locket::schema::setting::KEY), a name and P-256: the key of each certificate, by its
//! name; and the key of the account at each ACME directory, by the directory, which differs from
//! every certificate's, as an ACME server refuses a certificate of the account's key.

use locket::schema::identity::{Component, Seed};
use p256::ecdsa::SigningKey;
use p256::pkcs8::EncodePrivateKey as _;
use rustls::pki_types::PrivatePkcs8KeyDer;

/// The BLAKE3 `derive_key` context of a certificate's key.
const CERTIFICATE: &str = "locket 2026-12-11 reverse-proxy certificate key";

/// The BLAKE3 `derive_key` context of an ACME account's key.
const ACCOUNT: &str = "locket 2026-12-08 reverse-proxy account key";

/// Returns the private key of the certificate of the hostname `name`.
pub(crate) fn certificate(seed: &Seed<Component>, name: &str) -> PrivatePkcs8KeyDer<'static> {
    pkcs8(&p256(seed, CERTIFICATE, name))
}

/// Returns the private key of the account at the ACME directory `directory`.
pub(crate) fn account(seed: &Seed<Component>, directory: &str) -> PrivatePkcs8KeyDer<'static> {
    pkcs8(&p256(seed, ACCOUNT, directory))
}

/// Returns the P-256 key whose secret scalar is the first of the seed's derivations under
/// `context` of `name` and a round byte, from 0, that is a scalar of the curve, nonzero and below
/// its order.
fn p256(seed: &Seed<Component>, context: &'static str, name: &str) -> SigningKey {
    (0..=u8::MAX)
        .find_map(|round| {
            let derived = seed.derive(context, &[name.as_bytes(), &[round]]);
            SigningKey::from_slice(derived.as_slice()).ok()
        })
        .expect("one of 256 derivations is a scalar of the curve")
}

/// Returns `key` as PKCS #8.
fn pkcs8(key: &SigningKey) -> PrivatePkcs8KeyDer<'static> {
    let document = key.to_pkcs8_der().expect("a P-256 key encodes as PKCS #8");
    PrivatePkcs8KeyDer::from(document.as_bytes().to_vec())
}

#[cfg(test)]
mod tests {
    use locket::schema::identity::{Component, Root, Seed};

    use super::{account, certificate};

    /// Returns `reverse-proxy`'s seed on the host `cloud` of the locket `example`.
    fn seed() -> Seed<Component> {
        let host = Seed::<Root>::from_hex(&"07".repeat(32))
            .expect("a seed")
            .child(&"example".parse().expect("a name"))
            .child(&"cloud".parse().expect("a name"));
        host.component(&"reverse-proxy".parse().expect("a name"))
    }

    #[test]
    fn a_certificate_key_derives_from_the_proxys_key_and_name() {
        let seed = seed();
        let key = |name| certificate(&seed, name).secret_pkcs8_der().to_vec();
        assert_eq!(key("example.org"), key("example.org"));
        assert_ne!(key("example.org"), key("mail.example.org"));
        assert_ne!(
            key("example.org"),
            account(&seed, "example.org").secret_pkcs8_der().to_vec()
        );
    }
}
