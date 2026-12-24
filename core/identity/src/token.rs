//! What a provider verifies of a component: its host's P-256 key as a JWK, and the OIDC ID tokens
//! that the key signs.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use iroh_base::RelayUrl;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use serde::Serialize;

pub(crate) const LIFETIME: u64 = 60 * 60;

/// How far a host's clock may be ahead of a provider's, which refuses a token of a time that is yet to come.
const SKEW: u64 = 5 * 60;

/// Returns the issuer of the tokens of a locket whose relay is `relay`: its origin, without a path.
#[must_use]
pub fn issuer(relay: &RelayUrl) -> String {
    relay.origin().ascii_serialization()
}

/// The claims of an OIDC ID token; times are in seconds since the Unix epoch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Claims {
    #[serde(rename = "iss")]
    pub issuer: String,
    #[serde(rename = "sub")]
    pub subject: String,
    #[serde(rename = "aud")]
    pub audience: String,
    #[serde(rename = "iat")]
    pub issued: u64,
    #[serde(rename = "exp")]
    pub expires: u64,
}

impl Claims {
    /// Returns the claims of a token that is valid for an hour, of which five minutes are before `now`.
    #[must_use]
    pub fn new(issuer: String, subject: String, audience: String, now: u64) -> Claims {
        let issued = now.saturating_sub(SKEW);
        Claims {
            issuer,
            subject,
            audience,
            issued,
            expires: issued + LIFETIME,
        }
    }
}

#[derive(Serialize)]
struct Jwk {
    crv: &'static str,
    kty: &'static str,
    x: String,
    y: String,
}

impl Jwk {
    fn of(key: &VerifyingKey) -> Jwk {
        let point = key.to_sec1_point(false);
        let coordinate = |bytes: Option<&[u8]>| URL_SAFE_NO_PAD.encode(bytes.unwrap_or_default());
        Jwk {
            crv: "P-256",
            kty: "EC",
            x: coordinate(point.x().map(|x| x.as_slice())),
            y: coordinate(point.y().map(|y| y.as_slice())),
        }
    }

    fn thumbprint(&self) -> String {
        let canonical = serde_json::to_vec(self).expect("a JWK encodes as JSON");
        URL_SAFE_NO_PAD.encode(<sha2::Sha256 as sha2::Digest>::digest(canonical))
    }
}

/// Returns the public half of `key` as a JWK, with its thumbprint as the `kid`.
#[must_use]
pub fn jwk(key: &SigningKey) -> String {
    let public = Jwk::of(key.verifying_key());
    let value = serde_json::json!({
        "kty": public.kty,
        "crv": public.crv,
        "x": public.x,
        "y": public.y,
        "alg": "ES256",
        "use": "sig",
        "kid": public.thumbprint(),
    });
    value.to_string()
}

/// Returns the token of `claims`, signed by `key`.
#[must_use]
pub fn token(key: &SigningKey, claims: &Claims) -> String {
    let header = serde_json::json!({
        "alg": "ES256",
        "typ": "JWT",
        "kid": Jwk::of(key.verifying_key()).thumbprint(),
    });
    let encode = |value: Vec<u8>| URL_SAFE_NO_PAD.encode(value);
    let header = encode(header.to_string().into_bytes());
    let claims = encode(serde_json::to_vec(claims).expect("claims encode as JSON"));
    let signed = format!("{header}.{claims}");
    let signature: Signature = key.sign(signed.as_bytes());
    let signature = URL_SAFE_NO_PAD.encode(signature.to_bytes());
    format!("{signed}.{signature}")
}
