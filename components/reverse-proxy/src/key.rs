//! The private keys `reverse-proxy` derives from its key: each name's certificate's, and each ACME
//! directory's account's.

use std::fmt;
use std::str::FromStr;

use hex::FromHex as _;
use p256::ecdsa::SigningKey;
use p256::pkcs8::EncodePrivateKey as _;
use rustls::pki_types::PrivatePkcs8KeyDer;

/// The BLAKE3 `derive_key` context of a name's certificate's key.
const CERTIFICATE: &str = "locket 2026-12-08 reverse-proxy certificate key";

/// The BLAKE3 `derive_key` context of an ACME account's key.
const ACCOUNT: &str = "locket 2026-12-08 reverse-proxy account key";

/// The key the setting [`locket::setting::KEY`] holds.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Key([u8; 32]);

/// Why a setting is no key.
#[derive(Debug, thiserror::Error)]
#[error("invalid key")]
pub(crate) struct InvalidKey(#[source] hex::FromHexError);

impl FromStr for Key {
    type Err = InvalidKey;

    /// Parses 64 hexadecimal digits.
    fn from_str(s: &str) -> Result<Key, InvalidKey> {
        <[u8; 32]>::from_hex(s).map(Key).map_err(InvalidKey)
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key(..)")
    }
}

impl Key {
    /// Returns the private key of the certificate of the DNS name `name`.
    pub(crate) fn certificate(&self, name: &str) -> PrivatePkcs8KeyDer<'static> {
        self.derive(CERTIFICATE, name)
    }

    /// Returns the private key of the account at the ACME directory `directory`.
    pub(crate) fn account(&self, directory: &str) -> PrivatePkcs8KeyDer<'static> {
        self.derive(ACCOUNT, directory)
    }

    /// Returns the P-256 key whose secret scalar is the first BLAKE3 `derive_key` under `context`
    /// of the key, `name` and a round byte, from 0, that is a scalar of the curve, nonzero and
    /// below its order.
    fn derive(&self, context: &str, name: &str) -> PrivatePkcs8KeyDer<'static> {
        let signing = (0..=u8::MAX)
            .find_map(|round| {
                let mut hasher = blake3::Hasher::new_derive_key(context);
                hasher
                    .update(&self.0)
                    .update(name.as_bytes())
                    .update(&[round]);
                SigningKey::from_slice(hasher.finalize().as_bytes()).ok()
            })
            .expect("one of 256 derivations is a scalar of the curve");
        let document = signing
            .to_pkcs8_der()
            .expect("a P-256 key encodes as PKCS #8");
        PrivatePkcs8KeyDer::from(document.as_bytes().to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(byte: u8) -> Key {
        hex::encode([byte; 32]).parse().expect("a key")
    }

    #[test]
    fn a_key_derives_by_name_and_purpose() {
        let key = key(7);
        let name = key.certificate("example.org");
        assert_eq!(
            name.secret_pkcs8_der(),
            key.certificate("example.org").secret_pkcs8_der()
        );
        assert_ne!(
            name.secret_pkcs8_der(),
            key.certificate("other.example.org").secret_pkcs8_der()
        );
        assert_ne!(
            name.secret_pkcs8_der(),
            key.account("example.org").secret_pkcs8_der()
        );
    }

    #[test]
    fn another_key_derives_another() {
        let one = key(1).certificate("example.org");
        assert_ne!(
            one.secret_pkcs8_der(),
            key(2).certificate("example.org").secret_pkcs8_der()
        );
    }

    #[test]
    fn a_derived_key_is_one_rcgen_and_rustls_take() {
        let der = key(3).certificate("example.org");
        rcgen::KeyPair::try_from(&der).expect("rcgen takes it");
        let loaded = crate::tls::provider()
            .key_provider
            .load_private_key(der.into());
        assert!(loaded.is_ok());
    }

    #[test]
    fn a_key_is_64_hexadecimal_digits() {
        assert!("ab".repeat(32).parse::<Key>().is_ok());
        assert!("ab".repeat(31).parse::<Key>().is_err());
        assert!("zz".repeat(32).parse::<Key>().is_err());
    }
}
