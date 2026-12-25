//! The service account of [`StandIn`]: the OAuth 2.0 token endpoint exchanges a JWT signed by its key (RFC 7523)
//! for an access token.

use std::collections::BTreeMap;
use std::time::Duration;

use aws_lc_rs::signature::{
    KeyPair as _, RSA_PKCS1_2048_8192_SHA256, RsaKeyPair, UnparsedPublicKey,
};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use http::StatusCode;
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::pki_types::pem::PemObject as _;
use serde_json::{Value, json};

use super::{Refusal, StandIn, TOKEN_URI, answer};

/// The grant type of a JWT assertion (RFC 7523 section 2.1).
const JWT_BEARER: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";

/// The maximum validity of an assertion in seconds, from its issue time to its expiry.
const LIFETIME: u64 = 3600;

pub(super) fn unauthenticated() -> http::Response<Bytes> {
    let message = "Request had invalid authentication credentials. Expected OAuth 2 access \
                   token, login cookie or other valid authentication credential.";
    answer(
        StatusCode::UNAUTHORIZED,
        &json!({ "error": { "code": 401, "message": message, "status": "UNAUTHENTICATED" } }),
    )
}

pub(super) fn declined(refusal: Refusal) -> http::Response<Bytes> {
    match refusal {
        Refusal::Limited {
            forbidden: true, ..
        } => {
            let message = "Rate Limit Exceeded";
            let reason = json!({ "message": message, "domain": "usageLimits", "reason": "rateLimitExceeded" });
            let error = json!({ "code": 403, "message": message, "errors": [reason] });
            answer(StatusCode::FORBIDDEN, &json!({ "error": error }))
        }
        Refusal::Limited { .. } => {
            let message =
                "Quota exceeded for quota metric 'Queries' and limit 'Queries per minute'";
            let error = json!({ "code": 429, "message": message, "status": "RESOURCE_EXHAUSTED" });
            answer(StatusCode::TOO_MANY_REQUESTS, &json!({ "error": error }))
        }
        Refusal::Unavailable => {
            let message = "The service is currently unavailable.";
            let error = json!({ "code": 503, "message": message, "status": "UNAVAILABLE" });
            answer(StatusCode::SERVICE_UNAVAILABLE, &json!({ "error": error }))
        }
    }
}

fn ungranted(error: &str, description: &str) -> http::Response<Bytes> {
    answer(
        StatusCode::BAD_REQUEST,
        &json!({ "error": error, "error_description": description }),
    )
}

pub(super) fn query(request: &http::Request<Bytes>) -> BTreeMap<String, String> {
    let query = request.uri().query().unwrap_or_default();
    url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect()
}

pub(super) fn conflict(what: &str) -> http::Response<Bytes> {
    answer(
        StatusCode::CONFLICT,
        &json!({ "error": { "code": 409, "message": format!("{what} already exists") } }),
    )
}

impl StandIn {
    pub(super) fn assertion(
        &mut self,
        request: &http::Request<Bytes>,
        now: Duration,
    ) -> http::Response<Bytes> {
        let form: BTreeMap<String, String> = url::form_urlencoded::parse(request.body())
            .into_owned()
            .collect();
        if form.get("grant_type").map(String::as_str) != Some(JWT_BEARER) {
            return ungranted("unsupported_grant_type", "Invalid grant_type");
        }
        let assertion = form.get("assertion").map_or("", String::as_str);
        let Some(claims) = signed(assertion, &self.account.private_key) else {
            return ungranted("invalid_grant", "Invalid JWT Signature.");
        };
        if claims["iss"] != self.account.client_email.as_str() {
            return ungranted("invalid_grant", "Invalid email or User ID");
        }
        if claims["aud"] != TOKEN_URI {
            return ungranted("invalid_grant", "Invalid JWT: Failed audience check.");
        }
        if claims["scope"].as_str().is_none_or(str::is_empty) {
            return ungranted(
                "invalid_scope",
                "Invalid OAuth scope or ID token audience provided.",
            );
        }
        let now = now.as_secs();
        let timely = match (claims["iat"].as_u64(), claims["exp"].as_u64()) {
            (Some(issued), Some(expires)) => {
                issued <= now && now < expires && expires - issued <= LIFETIME
            }
            _ => false,
        };
        if !timely {
            let description = "Invalid JWT: Token must be a short-lived token (60 minutes) and in \
                               a reasonable timeframe. Check your iat and exp values in the JWT \
                               claim.";
            return ungranted("invalid_grant", description);
        }
        let access = format!("ya29.{}", self.tokens.len());
        self.tokens.insert(access.clone(), now + LIFETIME);
        answer(
            StatusCode::OK,
            &json!({ "access_token": access, "expires_in": LIFETIME, "token_type": "Bearer" }),
        )
    }
}

fn signed(assertion: &str, key: &str) -> Option<Value> {
    let mut parts = assertion.split('.');
    let (header, claims, signature) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let decoded = |part: &str| URL_SAFE_NO_PAD.decode(part).ok();
    let read = |part: &str| serde_json::from_slice::<Value>(&decoded(part)?).ok();
    if read(header)?["alg"] != "RS256" {
        return None;
    }
    let der = PrivatePkcs8KeyDer::from_pem_slice(key.as_bytes()).ok()?;
    let pair = RsaKeyPair::from_pkcs8(der.secret_pkcs8_der()).ok()?;
    let public = UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, pair.public_key().as_ref());
    let signed = format!("{header}.{claims}");
    public
        .verify(signed.as_bytes(), &decoded(signature)?)
        .ok()?;
    read(claims)
}
