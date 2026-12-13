//! The keys of `reverse-proxy`.
//!
//! The key of each certificate the component orders and serves is a `locket:identity` key named
//! by the certificate's hostname ([`Named`]). rustls's
//! [`SigningKey`](rustls::sign::SigningKey) and rcgen's [`SigningKey`](rcgen::SigningKey) sign
//! through `locket:identity`'s `sign`, so no certificate's private key is in the component.
//!
//! The component keeps two keys in memory. Each is listed in its grant's `keys`, and the command
//! seals it to the component's host as the setting with the key's name ([`held`]); it is the same
//! key `locket:identity` signs with under that name:
//!
//! - [`ACCOUNT`], the ACME account key. instant-acme 0.8 signs an account's requests only with a
//!   key it creates from PKCS #8 in memory, and does not support an external signer. If it adds
//!   one, the account will sign through `locket:identity` and the setting will be removed.
//! - [`RELAY`], the relay certificate's key. `iroh-relay`, a program on the host, reads the key
//!   it terminates TLS with from a file, which the component writes.

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use locket::setting;
use p256::ecdsa::{Signature, VerifyingKey};
use p256::pkcs8::EncodePublicKey as _;
use rustls::pki_types::SubjectPublicKeyInfoDer;
use rustls::{SignatureAlgorithm, SignatureScheme};

use crate::Error;
use crate::bindings::locket::identity::identity;

/// The setting name, and key name, of the ACME account key.
pub(crate) const ACCOUNT: &str = "account-key";

/// The setting name, and key name, of the relay certificate's key.
pub(crate) const RELAY: &str = "relay-key";

/// The scheme every key of the component signs with: ECDSA over P-256 with SHA-256.
const SCHEME: SignatureScheme = SignatureScheme::ECDSA_NISTP256_SHA256;

/// Returns the private key stored in the setting `name`, as PKCS #8 in PEM.
///
/// # Errors
///
/// Returns [`Error::Locket`] if the setting is absent, and [`Error::Order`] if it does not contain
/// a key.
pub(crate) fn held(name: &str) -> Result<rcgen::KeyPair, Error> {
    let pem: String = setting(name)?;
    rcgen::KeyPair::from_pem(&pem).map_err(crate::order("held key"))
}

/// A P-256 key of the component, stored by `locket:identity` under a name. It provides the public
/// key as SEC1 and as a SubjectPublicKeyInfo, and signatures as ECDSA over SHA-256 in DER.
#[derive(Debug, Clone)]
pub(crate) struct Named {
    name: String,
    /// The public half as a SEC1 point, uncompressed.
    point: Vec<u8>,
    /// The public half as a SubjectPublicKeyInfo (RFC 5280), DER.
    info: Vec<u8>,
}

impl Named {
    /// Returns the component's key named `name`, requesting its public key from
    /// `locket:identity`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Locket`] if `locket:identity` returns an error, and [`Error::Order`] if
    /// its response is not a P-256 JWK.
    pub(crate) fn new(name: &str) -> Result<Named, Error> {
        let jwk = identity::key(name).map_err(locket::schema::Error::from)?;
        let public = public(&jwk)?;
        let point = VerifyingKey::from(public)
            .to_sec1_point(false)
            .as_bytes()
            .to_vec();
        let info = public
            .to_public_key_der()
            .map_err(crate::order("named key"))?
            .as_bytes()
            .to_vec();
        Ok(Named {
            name: name.to_owned(),
            point,
            info,
        })
    }

    /// Signs `message` with the key and returns the signature: the `r` and `s` returned by
    /// `locket:identity`, encoded as DER.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Locket`] if `locket:identity` returns an error, and [`Error::Order`] if
    /// its response is not an ES256 signature.
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, Error> {
        let signed = identity::sign(&self.name, message).map_err(locket::schema::Error::from)?;
        let signature = Signature::from_slice(&signed).map_err(crate::order("signature"))?;
        Ok(signature.to_der().as_bytes().to_vec())
    }
}

/// Returns the P-256 public key encoded in the JWK `jwk` (RFC 7518 §6.2.1).
///
/// # Errors
///
/// Returns [`Error::Order`] if `jwk` is not a JWK of a P-256 point.
fn public(jwk: &str) -> Result<p256::PublicKey, Error> {
    let unread = || std::io::Error::other("no JWK of a P-256 key");
    let jwk: serde_json::Value = serde_json::from_str(jwk).map_err(crate::order("named key"))?;
    if jwk["kty"] != "EC" || jwk["crv"] != "P-256" {
        return Err(crate::order("named key")(unread()));
    }
    let coordinate = |name: &str| {
        let text = jwk[name].as_str().ok_or_else(unread)?;
        URL_SAFE_NO_PAD.decode(text).map_err(|_| unread())
    };
    let coordinates = coordinate("x").and_then(|x| Ok([vec![4], x, coordinate("y")?].concat()));
    let point = coordinates.map_err(crate::order("named key"))?;
    p256::PublicKey::from_sec1_bytes(&point).map_err(|_| crate::order("named key")(unread()))
}

impl rustls::sign::SigningKey for Named {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn rustls::sign::Signer>> {
        offered
            .contains(&SCHEME)
            .then(|| Box::new(self.clone()) as Box<dyn rustls::sign::Signer>)
    }

    fn public_key(&self) -> Option<SubjectPublicKeyInfoDer<'_>> {
        Some(SubjectPublicKeyInfoDer::from(self.info.as_slice()))
    }

    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::ECDSA
    }
}

impl rustls::sign::Signer for Named {
    /// Returns the signature of `message`, or the failure as [`rustls::Error::Other`], which
    /// marks it as the edge's failure and ends the handshake.
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, rustls::Error> {
        let other = |error| rustls::Error::Other(rustls::OtherError(Arc::new(error)));
        Named::sign(self, message).map_err(other)
    }

    fn scheme(&self) -> SignatureScheme {
        SCHEME
    }
}

impl rcgen::PublicKeyData for Named {
    fn der_bytes(&self) -> &[u8] {
        &self.point
    }

    fn algorithm(&self) -> &'static rcgen::SignatureAlgorithm {
        &rcgen::PKCS_ECDSA_P256_SHA256
    }
}

impl rcgen::SigningKey for Named {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        Named::sign(self, message).map_err(|_| rcgen::Error::RemoteKeyError)
    }
}
