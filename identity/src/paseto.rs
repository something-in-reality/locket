//! PASETO v4.public tokens: [`Claims`] signed by an ed25519 key ([`sign`]) and verified against
//! its public half ([`verify`]), by `pasetors`.
//!
//! The claims are `sub`, `iat` and `exp`, the times in RFC 3339. A token has no footer. A
//! person's token has no implicit assertion; a sign-in link's token has the link's
//! ([`sign_link`], [`verify_link`]), so neither verifies as the other.
//!
//! # Examples
//!
//! ```
//! use identity::SecretKey;
//! use identity::paseto::{self, Claims};
//!
//! let key = SecretKey::from_bytes(&[7; 32]);
//! let claims = Claims { subject: "alice@example.org".into(), issued: 1_000, expires: 2_000 };
//! let token = paseto::sign(&key, &claims);
//! assert_eq!(paseto::verify(&token, key.public().as_bytes(), 1_500)?, claims);
//! assert!(paseto::verify(&token, key.public().as_bytes(), 2_000).is_err());
//! # Ok::<(), identity::paseto::Error>(())
//! ```

use iroh_base::SecretKey;
use pasetors::Public;
use pasetors::keys::{AsymmetricPublicKey, AsymmetricSecretKey};
use pasetors::token::UntrustedToken;
use pasetors::version4::{PublicToken, V4};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

/// What a token states: whom it names, and when it was issued and expires, in seconds since the
/// Unix epoch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claims {
    /// Whom the token names: `sub`.
    pub subject: String,
    /// When it was issued: `iat`.
    pub issued: u64,
    /// When it expires: `exp`. It is not valid from then on.
    pub expires: u64,
}

/// Why a token is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// The text is not a v4.public token.
    #[error("invalid token")]
    Token,
    /// The key is not an ed25519 public key.
    #[error("invalid token key")]
    Key,
    /// The signature does not verify for the key.
    #[error("invalid token signature")]
    Signature,
    /// The signed message is not the claims' JSON.
    #[error("invalid token claims")]
    Claims,
    /// The token has expired.
    #[error("token expired")]
    Expired,
}

/// The claims as the token's JSON writes them.
#[derive(Serialize, Deserialize)]
struct Json {
    sub: String,
    iat: jiff::Timestamp,
    exp: jiff::Timestamp,
}

/// The implicit assertion of a sign-in link's token, which a person's token has none of.
const LINK: &[u8] = b"locket 2026-12-09 sign-in link";

/// Returns the token of `claims`, signed by `key`: a person's token.
///
/// # Panics
///
/// Panics where a time of `claims` is past the year 9999.
#[must_use]
pub fn sign(key: &SecretKey, claims: &Claims) -> String {
    signed(key, &message(claims), None, None)
}

/// Returns the claims of `token`, a person's token, whose signature `public_key` verifies and
/// which has not expired at `now`, in seconds since the Unix epoch.
///
/// # Errors
///
/// [`Error::Token`] where `token` is not a v4.public token, [`Error::Key`] where `public_key` is
/// no key, [`Error::Signature`] where the signature does not verify (a link's token among them),
/// [`Error::Claims`] where the message is not the claims, and [`Error::Expired`] from the token's
/// `exp` on.
pub fn verify(token: &str, public_key: &[u8; 32], now: u64) -> Result<Claims, Error> {
    claims(&opened(token, public_key, None)?, now)
}

/// Returns the token of `claims` that a sign-in link carries, signed by `key` with the link's
/// implicit assertion: [`verify`] refuses it, and [`verify_link`] alone takes it.
///
/// # Panics
///
/// Panics where a time of `claims` is past the year 9999.
#[must_use]
pub fn sign_link(key: &SecretKey, claims: &Claims) -> String {
    signed(key, &message(claims), None, Some(LINK))
}

/// Returns the claims of `token`, a sign-in link's token, as [`verify`] does a person's.
///
/// # Errors
///
/// As [`verify`]; [`Error::Signature`] for a person's token.
pub fn verify_link(token: &str, public_key: &[u8; 32], now: u64) -> Result<Claims, Error> {
    claims(&opened(token, public_key, Some(LINK))?, now)
}

/// Returns the message of a token of `claims`: their JSON.
///
/// # Panics
///
/// Panics where a time of `claims` is past the year 9999.
fn message(claims: &Claims) -> Vec<u8> {
    let time = |seconds: u64| {
        let seconds = i64::try_from(seconds).ok();
        let time = seconds.and_then(|seconds| jiff::Timestamp::from_second(seconds).ok());
        time.expect("a token's time is before the year 10000")
    };
    let json = Json {
        sub: claims.subject.clone(),
        iat: time(claims.issued),
        exp: time(claims.expires),
    };
    serde_json::to_vec(&json).expect("claims encode as JSON")
}

/// Returns the claims a token's `message` states, where they have not expired at `now`.
///
/// # Errors
///
/// [`Error::Claims`] where the message is not the claims, and [`Error::Expired`] from their `exp`
/// on.
fn claims(message: &[u8], now: u64) -> Result<Claims, Error> {
    let json: Json = serde_json::from_slice(message).map_err(|_| Error::Claims)?;
    let seconds =
        |time: jiff::Timestamp| u64::try_from(time.as_second()).map_err(|_| Error::Claims);
    let claims = Claims {
        subject: json.sub,
        issued: seconds(json.iat)?,
        expires: seconds(json.exp)?,
    };
    if now >= claims.expires {
        return Err(Error::Expired);
    }
    Ok(claims)
}

/// Returns the token of `message` and `footer`, signed by `key` with the implicit assertion
/// `implicit`.
fn signed(
    key: &SecretKey,
    message: &[u8],
    footer: Option<&[u8]>,
    implicit: Option<&[u8]>,
) -> String {
    let pair = Zeroizing::new([key.to_bytes(), *key.public().as_bytes()].concat());
    let key = AsymmetricSecretKey::<V4>::from(&pair).expect("an ed25519 seed and its public key");
    PublicToken::sign(&key, message, footer, implicit).expect("a non-empty message signs")
}

/// Returns the message of `token`, whose signature `public_key` verifies with the implicit
/// assertion `implicit`.
fn opened(token: &str, public_key: &[u8; 32], implicit: Option<&[u8]>) -> Result<Vec<u8>, Error> {
    let key = AsymmetricPublicKey::<V4>::from(public_key).map_err(|_| Error::Key)?;
    let token = UntrustedToken::<Public, V4>::try_from(token).map_err(|_| Error::Token)?;
    let trusted =
        PublicToken::verify(&key, &token, None, implicit).map_err(|error| match error {
            pasetors::errors::Error::Key => Error::Key,
            _ => Error::Signature,
        })?;
    Ok(trusted.payload().as_bytes().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    // The test vectors of PASETO's v4.public: 4-S-1, 4-S-2 and 4-S-3.
    const SEED: &str = "b4cbfb43df4ce210727d953e4a713307fa19bb7d9f85041438d9e11b942a3774";
    const PUBLIC: &str = "1eb9dbbbbc047c03fd70604e0071f0987e16b28b757225c11f00415d0e20b1a2";
    const MESSAGE: &str =
        r#"{"data":"this is a signed message","exp":"2022-01-01T00:00:00+00:00"}"#;
    const FOOTER: &str = r#"{"kid":"zVhMiPBP9fRf2snEcT7gFTioeA9COcNy9DfgL1W60haN"}"#;
    const VECTORS: [(&str, &str, &str); 3] = [
        (
            "",
            "",
            "v4.public.eyJkYXRhIjoidGhpcyBpcyBhIHNpZ25lZCBtZXNzYWdlIiwiZXhwIjoiMjAyMi0wMS0wMVQwMDow\
             MDowMCswMDowMCJ9bg_XBBzds8lTZShVlwwKSgeKpLT3yukTw6JUz3W4h_ExsQV-P0V54zemZDcAxFaSeef1QlX\
             EFtkqxT1ciiQEDA",
        ),
        (
            FOOTER,
            "",
            "v4.public.eyJkYXRhIjoidGhpcyBpcyBhIHNpZ25lZCBtZXNzYWdlIiwiZXhwIjoiMjAyMi0wMS0wMVQwMDow\
             MDowMCswMDowMCJ9v3Jt8mx_TdM2ceTGoqwrh4yDFn0XsHvvV_D0DtwQxVrJEBMl0F2caAdgnpKlt4p7xBnx1Hc\
             O-SPo8FPp214HDw.eyJraWQiOiJ6VmhNaVBCUDlmUmYyc25FY1Q3Z0ZUaW9lQTlDT2NOeTlEZmdMMVc2MGhhTiJ9",
        ),
        (
            FOOTER,
            r#"{"test-vector":"4-S-3"}"#,
            "v4.public.eyJkYXRhIjoidGhpcyBpcyBhIHNpZ25lZCBtZXNzYWdlIiwiZXhwIjoiMjAyMi0wMS0wMVQwMDow\
             MDowMCswMDowMCJ9NPWciuD3d0o5eXJXG5pJy-DiVEoyPYWs1YSTwWHNJq6DZD3je5gf-0M4JR9ipdUSJbIovzm\
             BECeaWmaqcaP0DQ.eyJraWQiOiJ6VmhNaVBCUDlmUmYyc25FY1Q3Z0ZUaW9lQTlDT2NOeTlEZmdMMVc2MGhhTiJ9",
        ),
    ];

    fn key() -> SecretKey {
        let mut seed = [0; 32];
        hex::decode_to_slice(SEED, &mut seed).expect("the seed is hex");
        SecretKey::from_bytes(&seed)
    }

    /// Returns `text` as an optional part of a token: `None` where it is empty.
    fn part(text: &str) -> Option<&[u8]> {
        (!text.is_empty()).then_some(text.as_bytes())
    }

    #[test]
    fn signing_matches_the_test_vectors() {
        assert_eq!(hex::encode(key().public().as_bytes()), PUBLIC);
        let public = *key().public().as_bytes();
        for (footer, implicit, token) in VECTORS {
            let signed = signed(&key(), MESSAGE.as_bytes(), part(footer), part(implicit));
            assert_eq!(signed, token);
            let opened = opened(token, &public, part(implicit));
            assert_eq!(opened, Ok(MESSAGE.as_bytes().to_vec()));
        }
    }

    #[test]
    fn a_token_verifies_under_its_key_and_its_implicit_assertion_alone() {
        let (_, implicit, token) = VECTORS[2];
        let public = *key().public().as_bytes();
        let other = *SecretKey::from_bytes(&[7; 32]).public().as_bytes();
        assert_eq!(opened(token, &other, part(implicit)), Err(Error::Signature));
        assert_eq!(opened(token, &public, None), Err(Error::Signature));
        let local = token.replacen("v4.public.", "v4.local.", 1);
        assert_eq!(opened(&local, &public, part(implicit)), Err(Error::Token));
        let short = &token[.."v4.public.".len() + 40];
        assert_eq!(opened(short, &public, part(implicit)), Err(Error::Token));
    }

    #[test]
    fn claims_round_trip_until_they_expire() {
        let claims = Claims {
            subject: "alice@example.org".into(),
            issued: 1_767_225_600,
            expires: 1_767_226_200,
        };
        let token = sign(&key(), &claims);
        let public = key().public();
        assert_eq!(
            verify(&token, public.as_bytes(), claims.issued),
            Ok(claims.clone())
        );
        assert_eq!(
            verify(&token, public.as_bytes(), claims.expires - 1),
            Ok(claims.clone())
        );
        assert_eq!(
            verify(&token, public.as_bytes(), claims.expires),
            Err(Error::Expired)
        );
        let other = SecretKey::from_bytes(&[7; 32]).public();
        assert_eq!(
            verify(&token, other.as_bytes(), claims.issued),
            Err(Error::Signature)
        );
    }

    #[test]
    fn a_link_s_token_is_no_person_s_token_and_a_person_s_token_is_no_link_s() {
        let claims = Claims {
            subject: "alice@example.org".into(),
            issued: 1_767_225_600,
            expires: 1_767_226_500,
        };
        let public = key().public();
        let link = sign_link(&key(), &claims);
        let person = sign(&key(), &claims);
        assert_eq!(
            verify_link(&link, public.as_bytes(), claims.issued),
            Ok(claims.clone())
        );
        assert_eq!(
            verify(&link, public.as_bytes(), claims.issued),
            Err(Error::Signature)
        );
        assert_eq!(
            verify_link(&person, public.as_bytes(), claims.issued),
            Err(Error::Signature)
        );
        assert_eq!(
            verify_link(&link, public.as_bytes(), claims.expires),
            Err(Error::Expired)
        );
    }

    // The claims' JSON is the registered claims, the times in RFC 3339.
    #[test]
    fn claims_are_written_as_registered_claims() {
        let claims = Claims {
            subject: "a".into(),
            issued: 0,
            expires: 1_640_995_200,
        };
        let token = sign(&key(), &claims);
        let message = opened(&token, key().public().as_bytes(), None).expect("the token opens");
        let json = String::from_utf8(message).expect("JSON is UTF-8");
        assert_eq!(
            json,
            r#"{"sub":"a","iat":"1970-01-01T00:00:00Z","exp":"2022-01-01T00:00:00Z"}"#
        );
    }

    #[test]
    fn claims_of_the_vectors_are_refused_as_not_ours() {
        let (_, _, token) = VECTORS[0];
        let public = key().public();
        assert_eq!(verify(token, public.as_bytes(), 0), Err(Error::Claims));
    }
}
