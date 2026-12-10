//! A service account's access token: a JWT its key signs (RFC 7523), exchanged at OAuth 2.0's
//! token endpoint.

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

/// How long an assertion is valid, in seconds: the longest Google takes.
const LIFETIME: u64 = 3600;

/// The grant of a JWT assertion (RFC 7523 section 2.1).
pub(crate) const GRANT: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";

/// Returns the service account's key in `json`, as Google writes it.
///
/// # Errors
///
/// [`Error::Reject`] where `json` is not a service account's key.
pub(crate) fn key(json: &str) -> Result<Key> {
    serde_json::from_str(json).map_err(|_| {
        Error::Reject("the setting `service-account` is no service account's key".into())
    })
}

/// Returns the JWT by which `key` asserts its service account at `now`, in seconds since the
/// Unix epoch: its header and claims, signed RS256.
///
/// # Errors
///
/// [`Error::Reject`] where the key's private key is no RSA key in PKCS #8 PEM.
pub(crate) fn assertion(key: &Key, now: u64) -> Result<String> {
    let invalid =
        || Error::Reject("the service account's private key is no RSA key in PKCS #8".into());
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
    .map_err(|_| Error::Reject("the service account's key failed to sign".into()))?;
    jwt.push('.');
    jwt.push_str(&URL_SAFE_NO_PAD.encode(signature));
    Ok(jwt)
}

/// Returns the JWT's header and claims, each as base64url of its JSON, joined by a dot.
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
    use super::*;

    fn test_key(private_key: &str) -> Key {
        Key {
            client_email: "locket@acme.iam.gserviceaccount.com".into(),
            private_key: private_key.into(),
            token_uri: "https://oauth2.googleapis.com/token".into(),
        }
    }

    // The claims name the service account, the token's scope and audience, and an hour from
    // `now`.
    #[test]
    fn an_assertion_claims_the_service_account() {
        let input = signing_input(&test_key(""), 1_700_000_000);
        let (header, claims) = input.split_once('.').expect("two parts");
        let decode = |part| -> serde_json::Value {
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).expect("base64url")).expect("JSON")
        };
        assert_eq!(decode(header), json!({ "alg": "RS256", "typ": "JWT" }));
        assert_eq!(
            decode(claims),
            json!({
                "iss": "locket@acme.iam.gserviceaccount.com",
                "scope": SCOPE,
                "aud": "https://oauth2.googleapis.com/token",
                "iat": 1_700_000_000u64,
                "exp": 1_700_003_600u64,
            })
        );
    }

    #[test]
    fn a_key_that_is_no_rsa_key_is_refused() {
        assert!(
            assertion(
                &test_key("-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n"),
                0
            )
            .is_err()
        );
        assert!(key("{}").is_err());
    }
}
