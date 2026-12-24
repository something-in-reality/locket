//! The credentials of [`StandIn`] and Cloud Storage's XML API.
//!
//! The OAuth 2.0 token endpoint exchanges a JWT signed by the service account's key (RFC 7523)
//! for an access token of the service account. A pool's provider accepts each token signed by its
//! keys for its audience, and the Security Token Service exchanges such a token for an access
//! token of the principal of its subject. A deleted provider is kept, as Google keeps it for 30
//! days: it admits no token, is listed only when asked, takes no update, blocks the creation of
//! another provider of its id, and is undeleted. A deleted pool is kept in the same way: it is
//! read with the state `DELETED`, its providers admit no token and take no change, it blocks the
//! creation of another pool of its id, and it is undeleted with its providers as they were.
//! The XML API reads and writes the objects of a managed folder, and lists them, for a principal to which the
//! folder's policy grants `roles/storage.objectUser`.

use std::collections::BTreeMap;
use std::time::Duration;

use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::signature::{
    ECDSA_P256_SHA256_FIXED, KeyPair as _, RSA_PKCS1_2048_8192_SHA256, RsaKeyPair,
    UnparsedPublicKey,
};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use http::{Method, StatusCode, header};
use percent_encoding::percent_decode_str;
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::pki_types::pem::PemObject as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Refusal, StandIn, TOKEN_URI, absent, answer, body, empty, invalid, paged, with};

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

pub(super) fn declined(request: &http::Request<Bytes>, refusal: Refusal) -> http::Response<Bytes> {
    let path = request.uri().path();
    let xml = request.uri().host() == Some("storage.googleapis.com")
        && !(path.starts_with("/storage/") || path.starts_with("/upload/"));
    match refusal {
        Refusal::Limited { .. } if xml => failed(StatusCode::TOO_MANY_REQUESTS, "SlowDown"),
        Refusal::Unavailable if xml => {
            failed(StatusCode::SERVICE_UNAVAILABLE, "ServiceUnavailable")
        }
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

const MODIFIED: &str = "Thu, 01 Jan 2026 00:00:00 GMT";

const LISTED: &str = "2026-01-01T00:00:00.000Z";

/// The header that names a copy's source as a percent-encoded `<bucket>/<object>`.
const COPY_SOURCE: &str = "x-goog-copy-source";

fn query(request: &http::Request<Bytes>) -> BTreeMap<String, String> {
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

fn refused(description: &str) -> http::Response<Bytes> {
    answer(
        StatusCode::BAD_REQUEST,
        &json!({ "error": "invalid_grant", "error_description": description }),
    )
}

fn failed(status: StatusCode, code: &str) -> http::Response<Bytes> {
    let mut response = http::Response::new(Bytes::from(format!(
        "<?xml version='1.0' encoding='UTF-8'?><Error><Code>{code}</Code></Error>"
    )));
    *response.status_mut() = status;
    response
}

fn xml(status: StatusCode, value: &impl Serialize) -> http::Response<Bytes> {
    let text = quick_xml::se::to_string(value).expect("the answer serializes as XML");
    let mut response = http::Response::new(Bytes::from(text));
    *response.status_mut() = status;
    response
}

/// Returns the entity tag of `content`: the first 16 bytes of its SHA-256 in hex, quoted.
fn tag(content: &[u8]) -> String {
    let hash = digest(&SHA256, content);
    let hex: String = hash.as_ref()[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("\"{hex}\"")
}

#[derive(Serialize)]
#[serde(rename = "ListBucketResult", rename_all = "PascalCase")]
struct Listing {
    name: String,
    prefix: String,
    key_count: usize,
    contents: Vec<Listed>,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Listed {
    key: String,
    size: usize,
    last_modified: &'static str,
    #[serde(rename = "ETag")]
    e_tag: String,
}

#[derive(Serialize)]
#[serde(rename = "InitiateMultipartUploadResult", rename_all = "PascalCase")]
struct Initiated {
    bucket: String,
    key: String,
    upload_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Completion {
    part: Vec<Part>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Part {
    part_number: u32,
}

#[derive(Serialize)]
#[serde(rename = "CompleteMultipartUploadResult", rename_all = "PascalCase")]
struct Completed {
    bucket: String,
    key: String,
    #[serde(rename = "ETag")]
    e_tag: String,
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
        self.tokens.insert(access.clone(), self.principal());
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

    /// Responds to a Security Token Service token exchange (RFC 8693) at `now`.
    pub(super) fn exchange(
        &mut self,
        request: &http::Request<Bytes>,
        now: Duration,
    ) -> http::Response<Bytes> {
        let form: BTreeMap<String, String> = url::form_urlencoded::parse(request.body())
            .into_owned()
            .collect();
        let field = |name: &str| form.get(name).map_or("", String::as_str);
        let audience = field("audience");
        let prefix = format!("//iam.googleapis.com/{}/", self.pooled());
        let Some((pool, provider)) = audience
            .strip_prefix(&prefix)
            .and_then(|rest| rest.split_once("/providers/"))
        else {
            return refused("the audience names no provider");
        };
        if !(self.pools.get(pool)).is_some_and(active) {
            return refused("the audience's pool does not exist");
        }
        if !(self.providers.get(&(pool.to_owned(), provider.to_owned()))).is_some_and(active) {
            return refused("the audience's provider does not exist");
        }
        let Some(subject) = self.admits(audience, field("subject_token"), now) else {
            return refused("the provider does not admit the token");
        };
        let principal = format!(
            "principal://iam.googleapis.com/{}/{pool}/subject/{subject}",
            self.pooled()
        );
        let access = format!("ya29.federated-{}", self.tokens.len());
        self.tokens.insert(access.clone(), principal);
        answer(
            StatusCode::OK,
            &json!({
                "access_token": access,
                "issued_token_type": "urn:ietf:params:oauth:token-type:access_token",
                "token_type": "Bearer",
                "expires_in": 3600,
            }),
        )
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

    /// Returns whether the sender of `request` has the managed folder of `bucket` that `object` is in.
    fn has(&self, request: &http::Request<Bytes>, bucket: &str, object: &str) -> bool {
        let principal = super::bearer(request).and_then(|token| self.tokens.get(token));
        let mut folders = self.folders.iter();
        principal.is_some_and(|principal| {
            folders.any(|((of, folder), policy)| {
                of == bucket && object.starts_with(folder) && grants(policy, principal)
            })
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

    pub(super) fn xml(&mut self, request: &http::Request<Bytes>) -> http::Response<Bytes> {
        let path = request.uri().path().trim_start_matches('/');
        let (bucket, object) = path.split_once('/').unwrap_or((path, ""));
        let decoded = |part: &str| percent_decode_str(part).decode_utf8_lossy().into_owned();
        let (bucket, object) = (decoded(bucket), decoded(object));
        if !self.buckets.contains_key(&bucket) {
            return failed(StatusCode::NOT_FOUND, "NoSuchBucket");
        }
        let query = query(request);
        let within = match query.get("prefix").filter(|_| object.is_empty()) {
            Some(prefix) => prefix,
            None => &object,
        };
        if !self.has(request, &bucket, within) {
            return failed(StatusCode::FORBIDDEN, "AccessDenied");
        }
        let upload = query.get("uploadId").cloned();
        let method = request.method().clone();
        if object.is_empty() {
            return match method {
                Method::GET => {
                    self.listing(&bucket, query.get("prefix").map_or("", String::as_str))
                }
                _ => failed(StatusCode::METHOD_NOT_ALLOWED, "MethodNotAllowed"),
            };
        }
        let key = (bucket.clone(), object.clone());
        match (method, upload) {
            (Method::POST, None) if query.contains_key("uploads") => {
                let mut free = (0_u32..).map(|id| format!("upload-{id}"));
                let id = free.find(|id| !self.parts.contains_key(id));
                let id = id.expect("an upload id is free");
                self.parts.insert(id.clone(), BTreeMap::new());
                let initiated = Initiated {
                    bucket,
                    key: object,
                    upload_id: id,
                };
                xml(StatusCode::OK, &initiated)
            }
            (Method::PUT, Some(id)) => {
                let number = query
                    .get("partNumber")
                    .and_then(|number| number.parse().ok());
                let (Some(number), Some(parts)) = (number, self.parts.get_mut(&id)) else {
                    return failed(StatusCode::NOT_FOUND, "NoSuchUpload");
                };
                parts.insert(number, request.body().to_vec());
                with(empty(StatusCode::OK), header::ETAG, &tag(request.body()))
            }
            (Method::POST, Some(id)) => {
                let completion: Result<Completion, _> =
                    quick_xml::de::from_reader(request.body().as_ref());
                let (Ok(completion), Some(parts)) = (completion, self.parts.remove(&id)) else {
                    return failed(StatusCode::BAD_REQUEST, "InvalidPart");
                };
                let mut content = Vec::new();
                for part in completion.part {
                    let Some(bytes) = parts.get(&part.part_number) else {
                        return failed(StatusCode::BAD_REQUEST, "InvalidPart");
                    };
                    content.extend_from_slice(bytes);
                }
                let e_tag = tag(&content);
                self.objects.insert(key, content);
                let completed = Completed {
                    bucket,
                    key: object,
                    e_tag,
                };
                xml(StatusCode::OK, &completed)
            }
            (Method::DELETE, Some(id)) => match self.parts.remove(&id) {
                Some(_) => empty(StatusCode::NO_CONTENT),
                None => failed(StatusCode::NOT_FOUND, "NoSuchUpload"),
            },
            (Method::PUT, None) => {
                let source = request.headers().get(COPY_SOURCE);
                let content = match source.and_then(|source| source.to_str().ok()) {
                    Some(source) => {
                        let source = percent_decode_str(source).decode_utf8_lossy();
                        let source = source.trim_start_matches('/');
                        let (from, name) = source.split_once('/').unwrap_or((source, ""));
                        let original = self.objects.get(&(from.to_owned(), name.to_owned()));
                        let Some(original) = original.cloned() else {
                            return failed(StatusCode::NOT_FOUND, "NoSuchKey");
                        };
                        original
                    }
                    None => request.body().to_vec(),
                };
                let e_tag = tag(&content);
                self.objects.insert(key, content);
                with(empty(StatusCode::OK), header::ETAG, &e_tag)
            }
            (Method::GET | Method::HEAD, None) => self.read(request, &key),
            (Method::DELETE, None) => match self.objects.remove(&key) {
                Some(_) => empty(StatusCode::NO_CONTENT),
                None => failed(StatusCode::NOT_FOUND, "NoSuchKey"),
            },
            _ => failed(StatusCode::METHOD_NOT_ALLOWED, "MethodNotAllowed"),
        }
    }

    fn listing(&self, bucket: &str, prefix: &str) -> http::Response<Bytes> {
        let contents: Vec<Listed> = (self.objects.iter())
            .filter(|((of, name), _)| of == bucket && name.starts_with(prefix))
            .map(|((_, name), content)| Listed {
                key: name.clone(),
                size: content.len(),
                last_modified: LISTED,
                e_tag: tag(content),
            })
            .collect();
        let listing = Listing {
            name: bucket.to_owned(),
            prefix: prefix.to_owned(),
            key_count: contents.len(),
            contents,
        };
        xml(StatusCode::OK, &listing)
    }

    fn read(
        &self,
        request: &http::Request<Bytes>,
        key: &(String, String),
    ) -> http::Response<Bytes> {
        let Some(content) = self.objects.get(key) else {
            return failed(StatusCode::NOT_FOUND, "NoSuchKey");
        };
        let range = request.headers().get(header::RANGE);
        let range = range
            .and_then(|range| range.to_str().ok())
            .and_then(|range| range.strip_prefix("bytes="))
            .and_then(|range| range.split_once('-'));
        let size = content.len();
        let (status, start, end) = match range {
            Some((start, end)) => {
                let start: usize = start.parse().unwrap_or(0);
                let end = end.parse::<usize>().map_or(size, |end| (end + 1).min(size));
                if start >= end {
                    return failed(StatusCode::RANGE_NOT_SATISFIABLE, "InvalidRange");
                }
                (StatusCode::PARTIAL_CONTENT, start, end)
            }
            None => (StatusCode::OK, 0, size),
        };
        let bytes = if request.method() == Method::HEAD {
            Bytes::new()
        } else {
            Bytes::copy_from_slice(&content[start..end])
        };
        let mut response = http::Response::new(bytes);
        *response.status_mut() = status;
        let response = with(response, header::CONTENT_LENGTH, &(end - start).to_string());
        let response = with(response, header::ETAG, &tag(content));
        let response = with(response, header::LAST_MODIFIED, MODIFIED);
        if status == StatusCode::PARTIAL_CONTENT {
            let range = format!("bytes {start}-{}/{size}", end - 1);
            return with(response, header::CONTENT_RANGE, &range);
        }
        response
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
    let unexpired = claims["exp"]
        .as_u64()
        .is_some_and(|expires| now.as_secs() < expires);
    let subject = claims["sub"].as_str()?;
    (verified.is_ok() && named && issued && unexpired && conditioned(provider, subject))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_principal_reads_writes_and_lists_its_own_folder_alone() {
        let mut google = StandIn::default();
        google.buckets.insert("home".to_owned(), json!({}));
        for host in ["cloud", "vm"] {
            let binding = json!({ "role": OBJECT_USER, "members": [host] });
            let folder = ("home".to_owned(), format!("backup/{host}/"));
            let policy = json!({ "bindings": [binding] });
            google.folders.insert(folder, policy);
            google.tokens.insert(host.to_owned(), host.to_owned());
            let object = ("home".to_owned(), format!("backup/{host}/config"));
            google.objects.insert(object, b"config".to_vec());
        }
        let mut sent = |method: Method, path: &str| {
            let uri = format!("https://storage.googleapis.com/home{path}");
            let request = http::Request::builder().method(method).uri(uri);
            let request = request.header(header::AUTHORIZATION, "Bearer cloud");
            google
                .xml(&request.body(Bytes::new()).expect("a request"))
                .status()
        };
        for path in ["/backup/cloud/config", "?prefix=backup/cloud/"] {
            assert_eq!(sent(Method::GET, path), StatusCode::OK, "{path}");
        }
        for path in [
            "/backup/vm/config",
            "?prefix=backup/vm/",
            "?prefix=backup/",
            "",
        ] {
            assert_eq!(sent(Method::GET, path), StatusCode::FORBIDDEN, "{path}");
        }
        assert_eq!(
            sent(Method::PUT, "/backup/vm/config"),
            StatusCode::FORBIDDEN
        );
        assert_eq!(sent(Method::DELETE, "/log/1"), StatusCode::FORBIDDEN);
    }
}
