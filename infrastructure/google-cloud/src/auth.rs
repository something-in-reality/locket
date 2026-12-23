//! A service account's access token, obtained by exchanging a JWT signed with the service
//! account's key (RFC 7523) at the OAuth 2.0 token endpoint.

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rustls_pki_types::PrivatePkcs8KeyDer;
use rustls_pki_types::pem::PemObject as _;
use serde_json::json;

use crate::error::{Error, Result};
use crate::wire::{Key, Token};

/// The scope of the token: every API of the project the service account may use.
const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";

/// How long an assertion is valid, in seconds. This is the maximum Google accepts.
const LIFETIME: u64 = 3600;

/// The grant type of a JWT assertion (RFC 7523 section 2.1).
pub(crate) const GRANT: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";

/// How long before it expires an access token is replaced, in seconds: longer than a request
/// takes to reach Google.
const MARGIN: u64 = 300;

/// An access token, and when it expires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Access {
    token: String,
    /// When the token expires, in seconds since the Unix epoch.
    expires: u64,
}

impl Access {
    /// Returns the access token `token`, obtained at `now`, in seconds since the Unix epoch.
    pub(crate) fn new(token: Token, now: u64) -> Access {
        Access {
            token: token.access_token,
            expires: now.saturating_add(token.expires_in),
        }
    }

    /// Returns the token if it may still be used at `now`, in seconds since the Unix epoch: until
    /// [`MARGIN`] seconds before it expires.
    pub(crate) fn at(&self, now: u64) -> Option<&str> {
        let fresh = now.saturating_add(MARGIN) < self.expires;
        fresh.then_some(self.token.as_str())
    }
}

/// Parses the service account's key from `json`, in the format Google writes it.
///
/// # Errors
///
/// Returns [`Error::Key`] if `json` is not a service account's key.
pub(crate) fn key(json: &str) -> Result<Key> {
    serde_json::from_str(json).map_err(Error::Key)
}

/// Returns a JWT that asserts the service account of `key` at `now`, in seconds since the Unix
/// epoch. The JWT's header and claims are signed with RS256.
///
/// # Errors
///
/// Returns [`Error::Pem`] if the private key in `key` is not in PKCS #8 PEM, [`Error::Rsa`] if
/// it is not an RSA key, and [`Error::Sign`] if signing with it fails.
pub(crate) fn assertion(key: &Key, now: u64) -> Result<String> {
    let der = PrivatePkcs8KeyDer::from_pem_slice(key.private_key.as_bytes()).map_err(Error::Pem)?;
    let pair = RsaKeyPair::from_pkcs8(der.secret_pkcs8_der()).map_err(Error::Rsa)?;
    let mut jwt = signing_input(key, now);
    let mut signature = vec![0; pair.public_modulus_len()];
    pair.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        jwt.as_bytes(),
        &mut signature,
    )
    .map_err(Error::Sign)?;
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

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use aws_lc_rs::signature::Ed25519KeyPair;
    use base64::engine::general_purpose::STANDARD;

    use super::*;

    /// Returns the key of a service account whose private key is `private_key`.
    fn key_of(private_key: &str) -> Key {
        Key {
            client_email: "locket@acme.iam.gserviceaccount.com".to_owned(),
            private_key: private_key.to_owned(),
            token_uri: "https://oauth2.googleapis.com/token".to_owned(),
        }
    }

    #[test]
    fn an_access_token_is_used_until_its_margin_before_it_expires() {
        let token = Token {
            access_token: "token".to_owned(),
            expires_in: 3599,
        };
        let access = Access::new(token, 1000);
        let expires = 1000 + 3599;
        assert_eq!(access.at(1000), Some("token"));
        assert_eq!(access.at(expires - MARGIN - 1), Some("token"));
        assert_eq!(access.at(expires - MARGIN), None);
        assert_eq!(access.at(expires), None);
    }

    #[test]
    fn a_key_that_is_not_json_is_refused() {
        assert_matches!(key("not json").err(), Some(Error::Key(_)));
    }

    #[test]
    fn a_private_key_that_is_not_pem_is_refused() {
        let assertion = assertion(&key_of("not a key"), 0);
        assert_matches!(assertion, Err(Error::Pem(_)));
    }

    #[test]
    fn a_private_key_that_is_not_rsa_is_refused() {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).expect("an Ed25519 key");
        let pem = format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            STANDARD.encode(pkcs8.as_ref())
        );
        let assertion = assertion(&key_of(&pem), 0);
        assert_matches!(assertion, Err(Error::Rsa(_)));
    }
}
