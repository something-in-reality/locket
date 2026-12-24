//! The credentials of [`StandIn`], and what they may write.
//!
//! The OAuth 2.0 token endpoint exchanges a JWT signed by the service account's key (RFC 7523)
//! for an access token of the service account. A pool's provider accepts each token signed by its
//! keys for its audience. A deleted provider is kept, as Google keeps it for 30 days: it admits no
//! token, is listed only when asked, takes no update, blocks the creation of another provider of its
//! id, and is undeleted. A deleted pool is kept in the same way: it is read with the state `DELETED`,
//! its providers admit no token and take no change, it blocks the creation of another pool of its id,
//! and it is undeleted with its providers as they were.

use std::collections::BTreeMap;
use std::time::Duration;

use aws_lc_rs::signature::{
    ECDSA_P256_SHA256_FIXED, KeyPair as _, RSA_PKCS1_2048_8192_SHA256, RsaKeyPair,
    UnparsedPublicKey,
};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use http::{Method, StatusCode};
use percent_encoding::percent_decode_str;
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::pki_types::pem::PemObject as _;
use serde_json::{Value, json};

use super::{Refusal, StandIn, TOKEN_URI, absent, answer, body, invalid, paged};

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

const OBJECT_USER: &str = "roles/storage.objectUser";

const POOLS: &str = "locations/global/workloadIdentityPools";

pub(super) fn query(request: &http::Request<Bytes>) -> BTreeMap<String, String> {
    let query = request.uri().query().unwrap_or_default();
    url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect()
}

fn done(response: &Value) -> http::Response<Bytes> {
    let name = response["name"].as_str().unwrap_or_default();
    answer(
        StatusCode::OK,
        &json!({ "name": format!("{name}/operations/done"), "done": true, "response": response }),
    )
}

/// Gives each field of `resource` that `mask` names its value in `changed`.
fn update(resource: &mut Value, changed: &Value, mask: &str) {
    for field in mask.split(',') {
        let pointer = format!("/{}", field.replace('.', "/"));
        let Some(value) = changed.pointer(&pointer) else {
            continue;
        };
        let (parent, last) = pointer.rsplit_once('/').unwrap_or_default();
        if let Some(Value::Object(parent)) = resource.pointer_mut(parent) {
            parent.insert(last.to_owned(), value.clone());
        }
    }
}

fn active(resource: &Value) -> bool {
    resource["state"] != "DELETED"
}

pub(super) fn conflict(what: &str) -> http::Response<Bytes> {
    answer(
        StatusCode::CONFLICT,
        &json!({ "error": { "code": 409, "message": format!("{what} already exists") } }),
    )
}

/// Returns IAM's error for a pool provider whose OIDC issuer is not an HTTPS URL, as Google
/// documents `oidc.issuerUri`.
fn unissued(provider: &Value) -> Option<http::Response<Bytes>> {
    let issuer = provider["oidc"]["issuerUri"].as_str().unwrap_or_default();
    let https = url::Url::parse(issuer).is_ok_and(|url| url.scheme() == "https");
    let message = format!("the issuer `{issuer}` must be an HTTPS endpoint");
    let error =
        json!({ "error": { "code": 400, "message": message, "status": "INVALID_ARGUMENT" } });
    (!https).then(|| answer(StatusCode::BAD_REQUEST, &error))
}

impl StandIn {
    fn pooled(&self) -> String {
        format!("projects/{}/{POOLS}", self.number)
    }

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

    pub(super) fn iam(&mut self, request: &http::Request<Bytes>) -> http::Response<Bytes> {
        let path = request.uri().path().to_owned();
        let below = format!("/v1/projects/{}/{POOLS}", self.project);
        let pools = self.pooled();
        let Some(rest) = path.strip_prefix(&below) else {
            return absent(&path);
        };
        let segments: Vec<&str> = rest.split('/').filter(|part| !part.is_empty()).collect();
        let query = query(request);
        let asked = |name: &str| query.get(name).cloned().unwrap_or_default();
        match (request.method().clone(), segments.as_slice()) {
            (Method::PATCH, [pool]) => {
                if let Some(refused) = self.unchangeable(pool) {
                    return refused;
                }
                let Some(stored) = self.pools.get_mut(*pool) else {
                    return absent(&path);
                };
                update(stored, &body(request), &asked("updateMask"));
                done(stored)
            }
            (Method::GET, [pool]) => self.pools.get(*pool).map_or_else(
                || absent(&path),
                |existing| answer(StatusCode::OK, existing),
            ),
            (Method::GET, [pool, "providers"]) => {
                if !self.pools.contains_key(*pool) {
                    return absent(&path);
                }
                let shown = asked("showDeleted") == "true";
                let listed: Vec<&Value> = (self.providers.iter())
                    .filter(|((of, _), provider)| of == pool && (shown || active(provider)))
                    .map(|(_, provider)| provider)
                    .collect();
                let (listed, next) = paged(&self.failures, request, listed);
                answer(
                    StatusCode::OK,
                    &json!({ "workloadIdentityPoolProviders": listed, "nextPageToken": next }),
                )
            }
            (Method::GET, [pool, "providers", provider]) => {
                let key = ((*pool).to_owned(), (*provider).to_owned());
                self.providers.get(&key).map_or_else(
                    || absent(&path),
                    |existing| answer(StatusCode::OK, existing),
                )
            }
            (Method::POST, []) => {
                let pool = asked("workloadIdentityPoolId");
                if self.pools.contains_key(&pool) {
                    return conflict(&pool);
                }
                let mut created = body(request);
                created["name"] = json!(format!("{pools}/{pool}"));
                created["state"] = json!("ACTIVE");
                self.pools.insert(pool, created.clone());
                done(&created)
            }
            (Method::POST, [undeleted]) => {
                let Some(pool) = undeleted.strip_suffix(":undelete") else {
                    return absent(&path);
                };
                match self.pools.get_mut(pool) {
                    Some(stored) if !active(stored) => {
                        stored["state"] = json!("ACTIVE");
                        done(stored)
                    }
                    Some(_) => invalid(&format!("{pool} is not deleted")),
                    None => absent(&path),
                }
            }
            (Method::POST, [pool, "providers"]) => {
                if let Some(refused) = self.unchangeable(pool) {
                    return refused;
                }
                let key = ((*pool).to_owned(), asked("workloadIdentityPoolProviderId"));
                if self.providers.contains_key(&key) {
                    return conflict(&key.1);
                }
                let mut created = body(request);
                if let Some(refused) = unissued(&created) {
                    return refused;
                }
                created["name"] = json!(format!("{pools}/{pool}/providers/{}", key.1));
                created["state"] = json!("ACTIVE");
                self.providers.insert(key, created.clone());
                done(&created)
            }
            (Method::PATCH, [pool, "providers", provider]) => {
                if let Some(refused) = self.unchangeable(pool) {
                    return refused;
                }
                let key = ((*pool).to_owned(), (*provider).to_owned());
                let changed = body(request);
                let Some(stored) = self.providers.get_mut(&key) else {
                    return absent(&path);
                };
                if !active(stored) {
                    return invalid(&format!("{provider} is deleted"));
                }
                let updated = &mut stored.clone();
                update(updated, &changed, &asked("updateMask"));
                if let Some(refused) = unissued(updated) {
                    return refused;
                }
                *stored = updated.clone();
                done(stored)
            }
            (Method::POST, [pool, "providers", undeleted]) => {
                let Some(provider) = undeleted.strip_suffix(":undelete") else {
                    return absent(&path);
                };
                if let Some(refused) = self.unchangeable(pool) {
                    return refused;
                }
                let key = ((*pool).to_owned(), provider.to_owned());
                match self.providers.get_mut(&key) {
                    Some(stored) if !active(stored) => {
                        stored["state"] = json!("ACTIVE");
                        done(stored)
                    }
                    Some(_) => invalid(&format!("{provider} is not deleted")),
                    None => absent(&path),
                }
            }
            (Method::DELETE, [pool, "providers", provider]) => {
                if let Some(refused) = self.unchangeable(pool) {
                    return refused;
                }
                let key = ((*pool).to_owned(), (*provider).to_owned());
                match self.providers.get_mut(&key) {
                    Some(stored) if active(stored) => {
                        stored["state"] = json!("DELETED");
                        done(stored)
                    }
                    _ => absent(&path),
                }
            }
            _ => absent(&path),
        }
    }

    fn unchangeable(&self, pool: &str) -> Option<http::Response<Bytes>> {
        match self.pools.get(pool) {
            None => Some(absent(pool)),
            Some(stored) if !active(stored) => Some(invalid(&format!("{pool} is deleted"))),
            Some(_) => None,
        }
    }

    /// Returns the subject of `token` if the provider that `audience` names admits it at `now`,
    /// measured from the Unix epoch: the token is signed by a key of the provider, names the
    /// audience, is issued by the provider's issuer, has not expired, and meets the provider's
    /// attribute condition.
    #[must_use]
    pub fn admits(&self, audience: &str, token: &str, now: Duration) -> Option<String> {
        let prefix = format!("//iam.googleapis.com/{}/", self.pooled());
        let (pool, provider) = audience.strip_prefix(&prefix)?.split_once("/providers/")?;
        self.pools.get(pool).filter(|pool| active(pool))?;
        let existing = self
            .providers
            .get(&(pool.to_owned(), provider.to_owned()))
            .filter(|provider| active(provider))?;
        admitted(existing, audience, token, now)
    }

    /// Returns the managed folders of buckets, as `<bucket>/<folder>`, in which the holder of `token` may write
    /// at `now`, through the provider that `audience` names.
    #[must_use]
    pub fn folders_of(&self, audience: &str, token: &str, now: Duration) -> Vec<String> {
        let Some(subject) = self.admits(audience, token, now) else {
            return Vec::new();
        };
        let pool = audience
            .split_once("/providers/")
            .map_or("", |(pool, _)| pool);
        let principal = format!("principal:{pool}/subject/{subject}");
        let folders = self.folders.iter();
        let folders = folders.filter(|(_, policy)| grants(policy, &principal));
        folders
            .map(|((bucket, folder), _)| format!("{bucket}/{folder}"))
            .collect()
    }

    /// Returns whether the component `component` of `host` may write in the managed folder `folder` of `bucket`,
    /// through a provider that is there.
    #[must_use]
    pub fn admits_to(&self, bucket: &str, folder: &str, component: &str, host: &str) -> bool {
        let provider = format!("host-{host}");
        let there = |(pool, id): &(String, String)| {
            *id == provider && self.pools.get(pool).is_some_and(active)
        };
        let mut providers = self.providers.iter();
        let folder = (self.folders).get(&(bucket.to_owned(), folder.to_owned()));
        providers.any(|(key, provider)| {
            let principal = format!(
                "principal://iam.googleapis.com/{}/{}/subject/component:{component}@{host}",
                self.pooled(),
                key.0
            );
            there(key)
                && active(provider)
                && folder.is_some_and(|policy| grants(policy, &principal))
        })
    }

    /// Answers a request for the managed folders of `bucket`, or for the policy of one.
    pub(super) fn managed_folders(
        &mut self,
        request: &http::Request<Bytes>,
        bucket: &str,
        rest: &[&str],
    ) -> http::Response<Bytes> {
        if !self.buckets.contains_key(bucket) {
            return absent(bucket);
        }
        match (request.method().clone(), rest) {
            (Method::GET, []) => {
                let folders = self.folders.keys().filter(|(of, _)| of == bucket);
                let folders = folders.map(|(_, name)| json!({ "bucket": bucket, "name": name }));
                let folders: Vec<Value> = folders.collect();
                let (items, next) = paged(&self.failures, request, folders.iter().collect());
                answer(
                    StatusCode::OK,
                    &json!({ "kind": "storage#managedFolders", "items": items, "nextPageToken": next }),
                )
            }
            (Method::POST, []) => {
                let folder = body(request);
                let name = folder["name"].as_str().unwrap_or_default();
                let key = (bucket.to_owned(), name.to_owned());
                if !name.ends_with('/') {
                    return invalid("the name of a managed folder ends with `/`");
                }
                if self.folders.contains_key(&key) {
                    return conflict(name);
                }
                self.folders
                    .insert(key, json!({ "bindings": [], "etag": "CAE=" }));
                answer(StatusCode::OK, &folder)
            }
            (method, [folder, "iam"]) => {
                let folder = percent_decode_str(folder).decode_utf8_lossy().into_owned();
                let Some(policy) = self.folders.get_mut(&(bucket.to_owned(), folder.clone()))
                else {
                    return absent(&folder);
                };
                if method == Method::PUT {
                    *policy = body(request);
                }
                answer(StatusCode::OK, policy)
            }
            _ => absent(bucket),
        }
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

/// Returns the subject of `token` if `provider` accepts it for `audience` at `now`.
fn admitted(provider: &Value, audience: &str, token: &str, now: Duration) -> Option<String> {
    let mut parts = token.split('.');
    let (header, claims, signature) = (parts.next()?, parts.next()?, parts.next()?);
    let decoded = |part: &str| URL_SAFE_NO_PAD.decode(part).ok();
    let read = |part: &str| serde_json::from_slice::<Value>(&decoded(part)?).ok();
    let (header, signed, claims) = (read(header)?, format!("{header}.{claims}"), read(claims)?);
    let oidc = &provider["oidc"];
    let jwks: Value = serde_json::from_str(oidc["jwksJson"].as_str()?).ok()?;
    let keys = jwks["keys"].as_array()?;
    let key = keys.iter().find(|key| key["kid"] == header["kid"])?;
    let point = [
        &[4][..],
        &decoded(key["x"].as_str()?)?,
        &decoded(key["y"].as_str()?)?,
    ]
    .concat();
    let verified = UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, point)
        .verify(signed.as_bytes(), &decoded(signature)?);
    let named = claims["aud"] == audience || claims["aud"] == format!("https:{audience}");
    let issued = claims["iss"] == oidc["issuerUri"];
    let (from, until) = (claims["iat"].as_u64()?, claims["exp"].as_u64()?);
    let timely = (from..until).contains(&now.as_secs());
    let subject = claims["sub"].as_str()?;
    (verified.is_ok() && named && issued && timely && conditioned(provider, subject))
        .then(|| subject.to_owned())
}

/// Returns whether the attribute condition of `provider`, if it has one, admits a token whose
/// subject is `subject`.
fn conditioned(provider: &Value, subject: &str) -> bool {
    let Some(condition) = provider["attributeCondition"].as_str() else {
        return true;
    };
    let listed = condition
        .strip_prefix("assertion.sub in [")
        .and_then(|rest| rest.strip_suffix(']'));
    let quoted = format!("'{subject}'");
    listed.is_some_and(|listed| listed.split(", ").any(|one| one == quoted))
}

/// Returns whether `policy` gives `principal` the objects of what it is the policy of.
fn grants(policy: &Value, principal: &str) -> bool {
    let mut bindings = policy["bindings"].as_array().into_iter().flatten();
    bindings.any(|binding| {
        let mut members = binding["members"].as_array().into_iter().flatten();
        binding["role"] == OBJECT_USER && members.any(|member| member == principal)
    })
}
