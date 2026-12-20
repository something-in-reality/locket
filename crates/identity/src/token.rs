//! The values that external services verify for a principal: its P-256 key as a JWK (RFC 7517),
//! its OIDC ID tokens (RFC 7519, ES256), and its ES256 signatures (RFC 7518 §3.4).
//!
//! A principal's P-256 key is the P-256 key of its seed
//! ([`Seed::p256_key`](crate::Seed::p256_key)): the seed its site's seed derives for the
//! component ([`Seed::component`](crate::Seed::component)), where a host's seed is the locket's
//! child by the host's name and the operator's site's the child `operator`. The operator is the
//! component `kernel` at the operator's site, so its tokens are signed with the key of that
//! component's seed. The kernel signs with a principal's key on behalf of the component that
//! requests it; the command computes the public half for any principal from the root key.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use iroh_base::RelayUrl;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use serde::Serialize;

/// The validity period of a token, in seconds: one hour.
pub(crate) const LIFETIME: u64 = 60 * 60;

/// Returns the issuer of the tokens of a locket whose relay is `relay`: the origin of the relay,
/// an HTTPS URL with no path, in the form used by OIDC's `iss` and by an identity provider's
/// issuer.
///
/// # Examples
///
/// ```
/// let relay = "https://relay.example.org/".parse()?;
/// assert_eq!(identity::issuer(&relay), "https://relay.example.org");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[must_use]
pub fn issuer(relay: &RelayUrl) -> String {
    relay.origin().ascii_serialization()
}

/// The claims of an OIDC ID token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Claims {
    /// The issuer: the locket's relay, as returned by [`issuer`].
    #[serde(rename = "iss")]
    pub issuer: String,
    /// The subject: the principal, as `component:<component>@<host>` or `operator`.
    #[serde(rename = "sub")]
    pub subject: String,
    /// The intended audience.
    #[serde(rename = "aud")]
    pub audience: String,
    /// When it was issued, in seconds since the Unix epoch.
    #[serde(rename = "iat")]
    pub issued: u64,
    /// When it expires, one hour after it was issued.
    #[serde(rename = "exp")]
    pub expires: u64,
}

impl Claims {
    /// Returns the claims of a token issued by `issuer` for `subject` and `audience` at
    /// `issued`, valid for one hour.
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

/// The public half of a P-256 key as a JWK, with its members in the order RFC 7638 requires.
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

    /// Returns the RFC 7638 thumbprint: the SHA-256 of the required members, in base64url.
    fn thumbprint(&self) -> String {
        let canonical = serde_json::to_vec(self).expect("a JWK encodes as JSON");
        URL_SAFE_NO_PAD.encode(<sha2::Sha256 as sha2::Digest>::digest(canonical))
    }
}

/// Returns the JWK (RFC 7517) of the public half of `key`, with its thumbprint (RFC 7638) as the
/// `kid`.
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

/// Returns the ES256 signature of `data` by `key`: `r` and `s`, 64 bytes in total.
fn sign(key: &SigningKey, data: &[u8]) -> [u8; 64] {
    let signature: Signature = key.sign(data);
    signature.to_bytes().into()
}

/// Returns the OIDC ID token of `claims`, signed by `key` with ES256, with the key's JWK
/// thumbprint as the `kid`.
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
///
/// # Panics
///
/// Never panics: [`Claims`] serialize to JSON.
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
    use serde_json::{Value, json};

    use super::*;
    use crate::fixture;
    use crate::level::Component;

    /// The private scalar `d` of the P-256 key of RFC 7515, appendix A.3, in base64url.
    const RFC_7515_KEY: &str = "jpsQnnGQmL-YBIffH1136cspYG6-0iY7X1fCE9-E9LI";

    /// The RFC 7638 thumbprint of the public half of [`RFC_7515_KEY`]: the SHA-256 of its
    /// required members, computed independently of this crate.
    const RFC_7515_THUMBPRINT: &str = "oKIywvGUpTVTyxMQ3bwIIeQUudfr_CkLMjCE19ECD-U";

    #[test]
    fn a_token_is_es256_valid_an_hour_for_its_audience() {
        let key = fixture::seed::<Component>([7; 32]).p256_key();
        let claims = Claims::new("locket".into(), "operator".into(), "sts".into(), 1000);
        let token = token(&key, &claims);
        let base64 = |text: &str| URL_SAFE_NO_PAD.decode(text).expect("base64url");
        let jwk: Value = serde_json::from_str(&jwk(&key)).expect("a JWK");
        let coordinate = |name: &str| base64(jwk[name].as_str().expect("a coordinate"));
        let point = [vec![4], coordinate("x"), coordinate("y")].concat();
        let public = VerifyingKey::from_sec1_bytes(&point).expect("a P-256 point");
        let (signed, signature) = token.rsplit_once('.').expect("a signed token");
        let signature = Signature::from_slice(&base64(signature)).expect("an ES256 signature");
        assert!(public.verify(signed.as_bytes(), &signature).is_ok());
        let (_, payload) = signed.split_once('.').expect("a header and claims");
        let payload: Value = serde_json::from_slice(&base64(payload)).expect("the claims");
        let expected =
            json!({ "iss": "locket", "sub": "operator", "aud": "sts", "iat": 1000, "exp": 4600 });
        assert_eq!(payload, expected);
    }

    #[test]
    fn a_jwk_thumbprint_is_rfc_7638s() {
        let scalar = URL_SAFE_NO_PAD.decode(RFC_7515_KEY).expect("base64url");
        let key = SigningKey::from_slice(&scalar).expect("a P-256 scalar");
        let jwk: Value = serde_json::from_str(&jwk(&key)).expect("a JWK");
        assert_eq!(jwk["kid"], RFC_7515_THUMBPRINT);
    }
}
