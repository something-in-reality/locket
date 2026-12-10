//! What the outside verifies of a principal: its P-256 key as a JWK (RFC 7517), its OIDC ID
//! tokens (RFC 7519, ES256), and its ES256 signatures (RFC 7518 §3.4).
//!
//! A principal's P-256 key is its seed's ([`Seed::p256_key`](crate::Seed::p256_key)): a
//! component's on its host, or the locket's for the operator. The kernel signs with it for the
//! component that asks; the command computes the public half of any principal's from the key.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use serde::Serialize;

/// How long a token is valid, in seconds: an hour.
pub const LIFETIME: u64 = 60 * 60;

/// The claims of an OIDC ID token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Claims {
    /// Who issued it: the locket's id.
    #[serde(rename = "iss")]
    pub issuer: String,
    /// Whom it names: the principal, as `component:<component>@<host>` or `operator`.
    #[serde(rename = "sub")]
    pub subject: String,
    /// Whom it is for.
    #[serde(rename = "aud")]
    pub audience: String,
    /// When it was issued, in seconds since the Unix epoch.
    #[serde(rename = "iat")]
    pub issued: u64,
    /// When it expires: [`LIFETIME`] after it was issued.
    #[serde(rename = "exp")]
    pub expires: u64,
}

impl Claims {
    /// Returns the claims of a token `issuer` issues of `subject` for `audience` at `issued`,
    /// valid for [`LIFETIME`].
    #[must_use]
    pub fn new(issuer: String, subject: String, audience: String, issued: u64) -> Claims {
        Claims {
            issuer,
            subject,
            audience,
            issued,
            expires: issued + LIFETIME,
        }
    }
}

/// The public half of a P-256 key as a JWK, its members in RFC 7638's order.
#[derive(Serialize)]
struct Jwk {
    crv: &'static str,
    kty: &'static str,
    x: String,
    y: String,
}

impl Jwk {
    /// Returns the JWK of `key`.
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

    /// Returns its thumbprint (RFC 7638): the SHA-256 of its required members, base64url.
    fn thumbprint(&self) -> String {
        let canonical = serde_json::to_vec(self).expect("a JWK encodes as JSON");
        URL_SAFE_NO_PAD.encode(<sha2::Sha256 as sha2::Digest>::digest(canonical))
    }
}

/// Returns the JWK (RFC 7517) of `key`'s public half, its `kid` its thumbprint (RFC 7638).
///
/// # Examples
///
/// ```
/// use identity::{Root, Seed};
///
/// let locket = Seed::<Root>::generate().child(&"home".parse()?);
/// let jwk = identity::jwk(&locket.p256_key());
/// assert!(jwk.contains(r#""kty":"EC""#) && jwk.contains(r#""alg":"ES256""#));
/// # Ok::<(), identity::Error>(())
/// ```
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

/// Returns `data`'s ES256 signature by `key`: its `r` and `s`, 64 bytes.
#[must_use]
pub fn sign(key: &SigningKey, data: &[u8]) -> [u8; 64] {
    let signature: Signature = key.sign(data);
    signature.to_bytes().into()
}

/// Returns the OIDC ID token of `claims`, signed by `key` with ES256, its `kid` the key's JWK
/// thumbprint.
///
/// # Examples
///
/// ```
/// use identity::{Claims, Root, Seed};
///
/// let locket = Seed::<Root>::generate().child(&"home".parse()?);
/// let claims = Claims::new("locket".into(), "operator".into(), "sts".into(), 0);
/// let token = identity::token(&locket.p256_key(), &claims);
/// assert_eq!(token.split('.').count(), 3);
/// # Ok::<(), identity::Error>(())
/// ```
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
    let signature = URL_SAFE_NO_PAD.encode(sign(key, signed.as_bytes()));
    format!("{signed}.{signature}")
}

#[cfg(test)]
mod tests {
    use p256::ecdsa::signature::Verifier as _;

    use super::*;
    use crate::{Root, Seed};

    fn key() -> SigningKey {
        let root = Seed::<Root>::from_hex(&"07".repeat(32)).expect("a seed");
        root.child(&"home".parse().expect("a name")).p256_key()
    }

    // A token's signature is ES256's over its header and claims, by the key its JWK states.
    #[test]
    fn a_token_is_signed_by_the_key_its_jwk_states() {
        let key = key();
        let claims = Claims::new("i".into(), "operator".into(), "a".into(), 10);
        let token = token(&key, &claims);
        let (signed, signature) = token.rsplit_once('.').expect("three parts");
        let signature = URL_SAFE_NO_PAD.decode(signature).expect("base64url");
        let signature = Signature::from_slice(&signature).expect("r and s");
        assert!(
            key.verifying_key()
                .verify(signed.as_bytes(), &signature)
                .is_ok()
        );
        let claims = signed.split('.').nth(1).expect("claims");
        let claims: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(claims).expect("base64url"))
                .expect("JSON");
        assert_eq!(claims["exp"], 10 + LIFETIME);
        assert_eq!(claims["sub"], "operator");
    }
}
