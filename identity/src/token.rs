//! [`token`]: an OIDC ID token of a host (a JWT, RFC 7519), signed with a P-256 key the host
//! derives ([`Seed::p256_key`](crate::Seed::p256_key)), which a relying party verifies against the
//! key's JWKS and never fetches from [`ISSUER`]. Google's Security Token Service exchanges one
//! for an access token of a workload identity pool's federated principal.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use serde_json::{Value as Json, json};

/// The issuer of every token, which a relying party takes as its provider's and never fetches.
pub const ISSUER: &str = "https://locket.invalid";

/// How long a token is valid: Google's STS takes a token that expires at most 24 hours after its
/// issue, and grants no access token longer than an hour.
pub const LIFETIME: Duration = Duration::from_hours(1);

/// Returns a token of `subject` for `audience`, signed with `key` and issued at `issued`, in
/// seconds since the Unix epoch: ES256, its key id the subject, issued by [`ISSUER`] and expiring
/// [`LIFETIME`] later.
#[must_use]
pub fn token(key: &SigningKey, subject: &str, audience: &str, issued: u64) -> String {
    let header = json!({ "alg": "ES256", "typ": "JWT", "kid": subject });
    let claims = json!({
        "iss": ISSUER,
        "sub": subject,
        "aud": audience,
        "iat": issued,
        "exp": issued + LIFETIME.as_secs(),
    });
    let encoded = |value: &Json| URL_SAFE_NO_PAD.encode(value.to_string());
    let signed = format!("{}.{}", encoded(&header), encoded(&claims));
    let signature: Signature = key.sign(signed.as_bytes());
    format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature.to_bytes()))
}
