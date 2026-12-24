//! A service account's access token, for which a JWT signed with the service account's key is exchanged
//! (RFC 7523).

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rustls_pki_types::PrivatePkcs8KeyDer;
use rustls_pki_types::pem::PemObject as _;
use serde_json::json;

use crate::error::{Error, Result};
use crate::wire::{Key, Token};

const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";

/// How long an assertion is valid, in seconds: the most that Google accepts.
const LIFETIME: u64 = 3600;

/// How far the host's clock may be ahead of Google's, which refuses an assertion of a time that is yet to come.
const SKEW: u64 = 300;

pub(crate) const GRANT: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";

/// How long before it expires a token is replaced, in seconds.
const MARGIN: u64 = 300;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Access {
    /// In seconds since the Unix epoch, as is each `now` here.
    expires: u64,
}

impl Access {
    pub(crate) fn new(token: &Token, now: u64) -> Access {
        Access {
            expires: now.saturating_add(token.expires_in),
        }
    }

    pub(crate) fn may_be_used(&self, now: u64) -> bool {
        now.saturating_add(MARGIN) < self.expires
    }
}

pub(crate) fn key(json: &str) -> Result<Key> {
    serde_json::from_str(json).map_err(Error::Key)
}

/// Returns a JWT that asserts the service account of `key`, signed with RS256.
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

fn signing_input(key: &Key, now: u64) -> String {
    let header = json!({ "alg": "RS256", "typ": "JWT" });
    let issued = now.saturating_sub(SKEW);
    let claims = json!({
        "iss": key.client_email,
        "scope": SCOPE,
        "aud": key.token_uri,
        "iat": issued,
        "exp": issued + LIFETIME,
    });
    let encode = |value: serde_json::Value| URL_SAFE_NO_PAD.encode(value.to_string());
    format!("{}.{}", encode(header), encode(claims))
}
