//! PASETO v4.public tokens: [`Claims`] signed by an ed25519 key ([`sign`]) and verified against
//! its public half ([`verify`]).
//!
//! A token is `v4.public.` followed by the base64url of the claims' JSON and the Ed25519
//! signature over their pre-authentication encoding, and optionally `.` and the base64url of a
//! footer. The claims are `sub`, `iat` and `exp`, the times in RFC 3339.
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

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use iroh_base::{PublicKey, SecretKey, Signature};
use serde::{Deserialize, Serialize};

/// The header of a v4.public token.
const HEADER: &str = "v4.public.";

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

/// Returns the token of `claims`, signed by `key`.
///
/// # Panics
///
/// Panics where a time of `claims` is past the year 9999.
pub fn sign(key: &SecretKey, claims: &Claims) -> String {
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
    let message = serde_json::to_vec(&json).expect("claims encode as JSON");
    signed(key, &message, b"", b"")
}

/// Returns the claims of `token`, whose signature `public_key` verifies and which has not
/// expired at `now`, in seconds since the Unix epoch.
///
/// # Errors
///
/// [`Error::Token`] where `token` is not a v4.public token, [`Error::Key`] where `public_key` is
/// no key, [`Error::Signature`] where the signature does not verify, [`Error::Claims`] where the
/// message is not the claims, and [`Error::Expired`] from the token's `exp` on.
pub fn verify(token: &str, public_key: &[u8; 32], now: u64) -> Result<Claims, Error> {
    let key = PublicKey::from_bytes(public_key).map_err(|_| Error::Key)?;
    let (message, _) = opened(token, &key, b"")?;
    let json: Json = serde_json::from_slice(&message).map_err(|_| Error::Claims)?;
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
fn signed(key: &SecretKey, message: &[u8], footer: &[u8], implicit: &[u8]) -> String {
    let signature = key.sign(&pae(&[HEADER.as_bytes(), message, footer, implicit]));
    let body = [message, &signature.to_bytes()].concat();
    let mut token = format!("{HEADER}{}", URL_SAFE_NO_PAD.encode(body));
    if !footer.is_empty() {
        token.push('.');
        token.push_str(&URL_SAFE_NO_PAD.encode(footer));
    }
    token
}

/// Returns the message and the footer of `token`, whose signature `key` verifies with the
/// implicit assertion `implicit`.
fn opened(token: &str, key: &PublicKey, implicit: &[u8]) -> Result<(Vec<u8>, Vec<u8>), Error> {
    let rest = token.strip_prefix(HEADER).ok_or(Error::Token)?;
    let decode = |text: &str| URL_SAFE_NO_PAD.decode(text).map_err(|_| Error::Token);
    let (body, footer) = match rest.split_once('.') {
        Some((body, footer)) => (decode(body)?, decode(footer)?),
        None => (decode(rest)?, Vec::new()),
    };
    let split = body
        .len()
        .checked_sub(Signature::LENGTH)
        .ok_or(Error::Token)?;
    let (message, signature) = body.split_at(split);
    let signature = Signature::from_bytes(signature.try_into().map_err(|_| Error::Token)?);
    let encoded = pae(&[HEADER.as_bytes(), message, &footer, implicit]);
    key.verify(&encoded, &signature)
        .map_err(|_| Error::Signature)?;
    Ok((message.to_vec(), footer))
}

/// Returns the pre-authentication encoding of `pieces`: their count, then each one's length and
/// bytes, each number as 64 bits little-endian with the top bit clear.
fn pae(pieces: &[&[u8]]) -> Vec<u8> {
    let number = |n: usize| (n as u64 & (u64::MAX >> 1)).to_le_bytes();
    let mut encoded = number(pieces.len()).to_vec();
    for piece in pieces {
        encoded.extend(number(piece.len()));
        encoded.extend_from_slice(piece);
    }
    encoded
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

    #[test]
    fn signing_matches_the_test_vectors() {
        assert_eq!(hex::encode(key().public().as_bytes()), PUBLIC);
        for (footer, implicit, token) in VECTORS {
            let signed = signed(
                &key(),
                MESSAGE.as_bytes(),
                footer.as_bytes(),
                implicit.as_bytes(),
            );
            assert_eq!(signed, token);
            let opened = opened(token, &key().public(), implicit.as_bytes());
            assert_eq!(
                opened,
                Ok((MESSAGE.as_bytes().to_vec(), footer.as_bytes().to_vec()))
            );
        }
    }

    #[test]
    fn a_token_verifies_under_its_key_and_its_implicit_assertion_alone() {
        let (_, implicit, token) = VECTORS[2];
        let other = SecretKey::from_bytes(&[7; 32]).public();
        assert_eq!(
            opened(token, &other, implicit.as_bytes()),
            Err(Error::Signature)
        );
        assert_eq!(opened(token, &key().public(), b""), Err(Error::Signature));
        let local = token.replacen("v4.public.", "v4.local.", 1);
        assert_eq!(
            opened(&local, &key().public(), implicit.as_bytes()),
            Err(Error::Token)
        );
        let short = &token[..HEADER.len() + 40];
        assert_eq!(
            opened(short, &key().public(), implicit.as_bytes()),
            Err(Error::Token)
        );
    }

    #[test]
    fn claims_round_trip_until_they_expire() {
        let claims = Claims {
            subject: "operator".into(),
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

    // The claims' JSON is the registered claims, the times in RFC 3339.
    #[test]
    fn claims_are_written_as_registered_claims() {
        let claims = Claims {
            subject: "a".into(),
            issued: 0,
            expires: 1_640_995_200,
        };
        let token = sign(&key(), &claims);
        let (message, _) = opened(&token, &key().public(), b"").expect("the token opens");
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
