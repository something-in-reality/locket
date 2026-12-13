//! A service account's access token, obtained by exchanging a JWT signed with the service
//! account's key (RFC 7523) at the OAuth 2.0 token endpoint.

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use locket::schema::{Error, Result};
use rustls_pki_types::PrivatePkcs8KeyDer;
use rustls_pki_types::pem::PemObject as _;
use serde_json::json;

use crate::wire::Key;

/// The scope of the token: every API of the project the service account may use.
const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";

/// How long an assertion is valid, in seconds. This is the maximum Google accepts.
const LIFETIME: u64 = 3600;

/// The grant type of a JWT assertion (RFC 7523 section 2.1).
pub(crate) const GRANT: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";

/// Parses the service account's key from `json`, in the format Google writes it.
///
/// # Errors
///
/// [`Error::Reject`] if `json` is not a service account's key.
pub(crate) fn key(json: &str) -> Result<Key> {
    serde_json::from_str(json)
        .map_err(|_| Error::Reject("setting `service-account` is not a service account key".into()))
}

/// Returns a JWT that asserts the service account of `key` at `now`, in seconds since the Unix
/// epoch. The JWT's header and claims are signed with RS256.
///
/// # Errors
///
/// [`Error::Reject`] if the private key in `key` is not an RSA key in PKCS #8 PEM.
pub(crate) fn assertion(key: &Key, now: u64) -> Result<String> {
    let invalid = || Error::Reject("service account private key is not a PKCS #8 RSA key".into());
    let der =
        PrivatePkcs8KeyDer::from_pem_slice(key.private_key.as_bytes()).map_err(|_| invalid())?;
    let pair = RsaKeyPair::from_pkcs8(der.secret_pkcs8_der()).map_err(|_| invalid())?;
    let mut jwt = signing_input(key, now);
    let mut signature = vec![0; pair.public_modulus_len()];
    pair.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        jwt.as_bytes(),
        &mut signature,
    )
    .map_err(|_| Error::Reject("failed to sign with the service account key".into()))?;
    jwt.push('.');
    jwt.push_str(&URL_SAFE_NO_PAD.encode(signature));
    Ok(jwt)
}

/// Returns the JWT's header and claims, each encoded as base64url of its JSON, joined by a dot.
fn signing_input(key: &Key, now: u64) -> String {
    let header = json!({ "alg": "RS256", "typ": "JWT" });
    let claims = json!({
        "iss": key.client_email,
        "scope": SCOPE,
        "aud": key.token_uri,
        "iat": now,
        "exp": now + LIFETIME,
    });
    let encode = |value: serde_json::Value| URL_SAFE_NO_PAD.encode(value.to_string());
    format!("{}.{}", encode(header), encode(claims))
}
