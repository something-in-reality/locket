//! The keys of `reverse-proxy`.
//!
//! The key of each certificate it orders and serves is `locket:identity`'s, named by the
//! certificate's hostname ([`Named`]): rustls's [`SigningKey`](rustls::sign::SigningKey) and
//! rcgen's [`SigningKey`](rcgen::SigningKey) sign through `locket:identity`'s `sign`, so no
//! certificate's private key is in the component.
//!
//! Two keys it holds in memory, each its grant `keys` names and the command seals to its host as
//! the setting of the key's name ([`held`]), the key `locket:identity` signs with by that name:
//!
//! - [`ACCOUNT`], the ACME account's: instant-acme 0.8 signs an account's requests only with
//!   a key it makes from PKCS #8 in memory, and has no external signer. Where it gains one, the
//!   account signs through `locket:identity` and the setting goes.
//! - [`RELAY`], the relay's certificate's: `iroh-relay`, a program of the host, reads the key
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

/// The setting, and the name of the key, of the ACME account.
pub(crate) const ACCOUNT: &str = "account-key";

/// The setting, and the name of the key, of the relay's certificate.
pub(crate) const RELAY: &str = "relay-key";

/// The scheme every key of the component signs with: ECDSA over P-256 with SHA-256.
const SCHEME: SignatureScheme = SignatureScheme::ECDSA_NISTP256_SHA256;

/// The private key the setting `name` holds, PKCS #8 in PEM.
///
/// # Errors
///
/// Returns [`Error::Locket`] where the setting is absent, and [`Error::Order`] where it holds no
/// key.
pub(crate) fn held(name: &str) -> Result<rcgen::KeyPair, Error> {
    let pem: String = setting(name)?;
    rcgen::KeyPair::from_pem(&pem).map_err(crate::order("held key"))
}

/// A P-256 key of the component's that `locket:identity` holds, by its name: its public half as
/// SEC1 and as a SubjectPublicKeyInfo, and its signatures, ECDSA over SHA-256 in DER.
#[derive(Debug, Clone)]
pub(crate) struct Named {
    name: String,
    /// The public half as a SEC1 point, uncompressed.
    point: Vec<u8>,
    /// The public half as a SubjectPublicKeyInfo (RFC 5280), DER.
    info: Vec<u8>,
}

impl Named {
    /// Returns the component's key named `name`, its public half asked of `locket:identity`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Locket`] where `locket:identity` answers an error, and [`Error::Order`]
    /// where its answer is no P-256 JWK.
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

    /// Returns the signature of `message` by the key: `locket:identity`'s `r` and `s`, as DER.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Locket`] where `locket:identity` answers an error, and [`Error::Order`]
    /// where its answer is no ES256 signature.
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, Error> {
        let signed = identity::sign(&self.name, message).map_err(locket::schema::Error::from)?;
        let signature = Signature::from_slice(&signed).map_err(crate::order("signature"))?;
        Ok(signature.to_der().as_bytes().to_vec())
    }
}

/// Returns the P-256 public key the JWK `jwk` states (RFC 7518 §6.2.1).
///
/// # Errors
///
/// Returns [`Error::Order`] where `jwk` is no JWK of a point of P-256.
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
    /// Returns the signature of `message`, or the failure as [`rustls::Error::Other`]: the
    /// edge's own, which ends the handshake.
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
