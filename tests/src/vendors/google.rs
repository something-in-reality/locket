//! [`Google`]'s credentials and Cloud Storage's XML API: OAuth 2.0's token endpoint exchanges a
//! JWT the service account's key signs (RFC 7523) for an access token of the service account; a
//! pool's provider admits each token its keys sign for its audience, the Security Token Service
//! exchanges such a token for an access token of its subject's principal, and the XML API reads
//! and writes the objects of a bucket whose policy grants that principal
//! `roles/storage.objectAdmin`.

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
use http::{HeaderValue, Method, StatusCode, header};
use percent_encoding::percent_decode_str;
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::pki_types::pem::PemObject as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    Google, NUMBER, PROJECT, SERVICE_ACCOUNT_KEY, TOKEN_URI, absent, answer, body, empty,
    service_account,
};

/// The grant of a JWT assertion (RFC 7523 section 2.1).
const JWT_BEARER: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";

/// The longest an assertion may be valid for, from its issue to its expiry.
const LIFETIME: u64 = 3600;

/// Returns the principal an access token of the service account names.
pub(super) fn service_account_principal() -> String {
    format!("serviceAccount:{}", service_account())
}

/// Returns Google's answer to a request without an access token it issued for the principal the
/// API admits.
pub(super) fn unauthenticated() -> http::Response<Bytes> {
    let message = "Request had invalid authentication credentials. Expected OAuth 2 access \
                   token, login cookie or other valid authentication credential.";
    answer(
        StatusCode::UNAUTHORIZED,
        &json!({ "error": { "code": 401, "message": message, "status": "UNAUTHENTICATED" } }),
    )
}

/// Returns OAuth 2.0's refusal of a grant, `error`, for `description`.
fn ungranted(error: &str, description: &str) -> http::Response<Bytes> {
    answer(
        StatusCode::BAD_REQUEST,
        &json!({ "error": error, "error_description": description }),
    )
}

/// The role a bucket's policy grants a principal that reads and writes its objects.
const OBJECT_ADMIN: &str = "roles/storage.objectAdmin";

/// When the XML API states each object was last modified, in a header's form.
const MODIFIED: &str = "Thu, 01 Jan 2026 00:00:00 GMT";

/// When the XML API states each object was last modified, in a listing's form.
const LISTED: &str = "2026-01-01T00:00:00.000Z";

/// The header of a copy's source: `<bucket>/<object>`, percent-encoded.
const COPY_SOURCE: &str = "x-goog-copy-source";

/// The prefix of the name of each workload identity pool of the project, as IAM names it.
fn pools() -> String {
    format!("projects/{NUMBER}/locations/global/workloadIdentityPools")
}

/// Returns `request`'s query, by name.
fn query(request: &http::Request<Bytes>) -> BTreeMap<String, String> {
    let query = request.uri().query().unwrap_or_default();
    url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect()
}

/// Returns the answer of a long-running operation of IAM, done, whose response is `held`.
fn done(held: &Value) -> http::Response<Bytes> {
    let name = held["name"].as_str().unwrap_or_default();
    answer(
        StatusCode::OK,
        &json!({ "name": format!("{name}/operations/done"), "done": true, "response": held }),
    )
}

/// Returns Google's answer that `what` exists already.
fn conflict(what: &str) -> http::Response<Bytes> {
    answer(
        StatusCode::CONFLICT,
        &json!({ "error": { "code": 409, "message": format!("{what} already exists") } }),
    )
}

/// Returns IAM's refusal of a pool's provider whose OIDC issuer is no HTTPS URL, as Google
/// states `oidc.issuerUri`; `None` where `provider` states one.
fn unissued(provider: &Value) -> Option<http::Response<Bytes>> {
    let issuer = provider["oidc"]["issuerUri"].as_str().unwrap_or_default();
    let https = url::Url::parse(issuer).is_ok_and(|url| url.scheme() == "https");
    let message = format!("the issuer `{issuer}` must be an HTTPS endpoint");
    let error =
        json!({ "error": { "code": 400, "message": message, "status": "INVALID_ARGUMENT" } });
    (!https).then(|| answer(StatusCode::BAD_REQUEST, &error))
}

/// Returns the Security Token Service's refusal of an exchange, for `description`.
fn refused(description: &str) -> http::Response<Bytes> {
    answer(
        StatusCode::BAD_REQUEST,
        &json!({ "error": "invalid_grant", "error_description": description }),
    )
}

/// Returns the XML API's error `code` of `status`.
fn failed(status: StatusCode, code: &str) -> http::Response<Bytes> {
    let mut response = http::Response::new(Bytes::from(format!(
        "<?xml version='1.0' encoding='UTF-8'?><Error><Code>{code}</Code></Error>"
    )));
    *response.status_mut() = status;
    response
}

/// Returns an answer of `status` whose body is `value` as XML.
fn xml(status: StatusCode, value: &impl Serialize) -> http::Response<Bytes> {
    let text = quick_xml::se::to_string(value).expect("the answer serializes as XML");
    let mut response = http::Response::new(Bytes::from(text));
    *response.status_mut() = status;
    response
}

/// Returns the entity tag of `content`: its SHA-256 in hex, quoted.
fn tag(content: &[u8]) -> String {
    let hash = digest(&SHA256, content);
    let hex: String = hash.as_ref()[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("\"{hex}\"")
}

/// Returns `response` with the header `name` of `value`.
fn with(
    mut response: http::Response<Bytes>,
    name: header::HeaderName,
    value: &str,
) -> http::Response<Bytes> {
    let value = HeaderValue::from_str(value).expect("a header's value");
    response.headers_mut().insert(name, value);
    response
}

/// A bucket's listing of the XML API.
#[derive(Serialize)]
#[serde(rename = "ListBucketResult", rename_all = "PascalCase")]
struct Listing {
    name: String,
    prefix: String,
    key_count: usize,
    contents: Vec<Listed>,
}

/// An object of a [`Listing`].
#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Listed {
    key: String,
    size: usize,
    last_modified: &'static str,
    #[serde(rename = "ETag")]
    e_tag: String,
}

/// The answer of a multipart upload begun.
#[derive(Serialize)]
#[serde(rename = "InitiateMultipartUploadResult", rename_all = "PascalCase")]
struct Initiated {
    bucket: String,
    key: String,
    upload_id: String,
}

/// The request that completes a multipart upload: the parts, in order.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Completion {
    part: Vec<Part>,
}

/// A part a [`Completion`] names.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Part {
    part_number: u32,
}

/// The answer of a multipart upload completed.
#[derive(Serialize)]
#[serde(rename = "CompleteMultipartUploadResult", rename_all = "PascalCase")]
struct Completed {
    bucket: String,
    key: String,
    #[serde(rename = "ETag")]
    e_tag: String,
}

impl Google {
    /// Answers a request of OAuth 2.0's token endpoint at `now`: a JWT bearer grant whose
    /// assertion the service account's key signs RS256, issued by the service account for the
    /// endpoint with a scope, and valid at `now` for at most an hour, is exchanged for an access
    /// token of the service account.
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
        let Some(claims) = signed(assertion) else {
            return ungranted("invalid_grant", "Invalid JWT Signature.");
        };
        if claims["iss"] != service_account().as_str() {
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
        self.tokens
            .insert(access.clone(), service_account_principal());
        answer(
            StatusCode::OK,
            &json!({ "access_token": access, "expires_in": LIFETIME, "token_type": "Bearer" }),
        )
    }

    /// Answers a request of Workload Identity Federation's API of the project: a pool and its
    /// providers made, read, changed and deleted, each change an operation done at once.
    pub(super) fn iam(&mut self, request: &http::Request<Bytes>) -> http::Response<Bytes> {
        let path = request.uri().path().to_owned();
        let below = format!("/v1/projects/{PROJECT}/locations/global/workloadIdentityPools");
        let Some(rest) = path.strip_prefix(&below) else {
            return absent(&path);
        };
        let segments: Vec<&str> = rest.split('/').filter(|part| !part.is_empty()).collect();
        let query = query(request);
        let asked = |name: &str| query.get(name).cloned().unwrap_or_default();
        match (request.method().clone(), segments.as_slice()) {
            (Method::GET, [pool]) => self
                .pools
                .get(*pool)
                .map_or_else(|| absent(&path), |held| answer(StatusCode::OK, held)),
            (Method::GET, [pool, "providers", provider]) => {
                let key = ((*pool).to_owned(), (*provider).to_owned());
                self.providers
                    .get(&key)
                    .map_or_else(|| absent(&path), |held| answer(StatusCode::OK, held))
            }
            (Method::POST, []) => {
                let pool = asked("workloadIdentityPoolId");
                if self.pools.contains_key(&pool) {
                    return conflict(&pool);
                }
                let mut held = body(request);
                held["name"] = json!(format!("{}/{pool}", pools()));
                held["state"] = json!("ACTIVE");
                self.pools.insert(pool, held.clone());
                done(&held)
            }
            (Method::POST, [pool, "providers"]) => {
                if !self.pools.contains_key(*pool) {
                    return absent(pool);
                }
                let key = ((*pool).to_owned(), asked("workloadIdentityPoolProviderId"));
                if self.providers.contains_key(&key) {
                    return conflict(&key.1);
                }
                let mut held = body(request);
                if let Some(refused) = unissued(&held) {
                    return refused;
                }
                held["name"] = json!(format!("{}/{pool}/providers/{}", pools(), key.1));
                held["state"] = json!("ACTIVE");
                self.providers.insert(key, held.clone());
                done(&held)
            }
            (Method::PATCH, [pool, "providers", provider]) => {
                let key = ((*pool).to_owned(), (*provider).to_owned());
                let changed = body(request);
                let Some(stored) = self.providers.get_mut(&key) else {
                    return absent(&path);
                };
                let held = &mut stored.clone();
                for field in asked("updateMask").split(',') {
                    let pointer = format!("/{}", field.replace('.', "/"));
                    if let Some(value) = changed.pointer(&pointer) {
                        let (parent, last) = pointer.rsplit_once('/').unwrap_or_default();
                        let parent = if parent.is_empty() {
                            Some(&mut *held)
                        } else {
                            held.pointer_mut(parent)
                        };
                        if let Some(Value::Object(parent)) = parent {
                            parent.insert(last.to_owned(), value.clone());
                        }
                    }
                }
                if let Some(refused) = unissued(held) {
                    return refused;
                }
                *stored = held.clone();
                done(stored)
            }
            (Method::DELETE, [pool]) => {
                let Some(held) = self.pools.remove(*pool) else {
                    return absent(&path);
                };
                self.providers.retain(|(held, _), _| held != pool);
                done(&held)
            }
            _ => absent(&path),
        }
    }

    /// Answers a token exchange of the Security Token Service (RFC 8693): a JWT a pool's provider
    /// admits, for the provider's audience, is exchanged for an access token of the principal of
    /// its subject in the pool.
    pub(super) fn exchange(&mut self, request: &http::Request<Bytes>) -> http::Response<Bytes> {
        let form: BTreeMap<String, String> = url::form_urlencoded::parse(request.body())
            .into_owned()
            .collect();
        let field = |name: &str| form.get(name).map_or("", String::as_str);
        let audience = field("audience");
        let prefix = format!("//iam.googleapis.com/{}/", pools());
        let Some((pool, provider)) = audience
            .strip_prefix(&prefix)
            .and_then(|rest| rest.split_once("/providers/"))
        else {
            return refused("the audience names no provider");
        };
        let key = (pool.to_owned(), provider.to_owned());
        let Some(held) = self.providers.get(&key) else {
            return refused("the audience's provider does not exist");
        };
        let Some(subject) = admitted(held, audience, field("subject_token")) else {
            return refused("the provider does not admit the token");
        };
        let principal = format!(
            "principal://iam.googleapis.com/{}/{pool}/subject/{subject}",
            pools()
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

    /// Returns the policy of `bucket`, which grants nothing until one is set.
    pub(super) fn policy(&self, bucket: &str) -> Value {
        self.iam.get(bucket).cloned().unwrap_or_else(|| {
            json!({
                "kind": "storage#policy",
                "resourceId": format!("projects/_/buckets/{bucket}"),
                "bindings": [],
                "etag": "CAE=",
            })
        })
    }

    /// Returns whether `request` bears an access token of a principal `bucket`'s policy grants its
    /// objects.
    fn grants(&self, request: &http::Request<Bytes>, bucket: &str) -> bool {
        let bearer = request.headers().get(header::AUTHORIZATION);
        let bearer = bearer.and_then(|value| value.to_str().ok());
        let Some(principal) = bearer
            .and_then(|value| value.strip_prefix("Bearer "))
            .and_then(|token| self.tokens.get(token))
        else {
            return false;
        };
        let policy = self.policy(bucket);
        let bindings = policy["bindings"].as_array().cloned().unwrap_or_default();
        bindings.iter().any(|binding| {
            let members = binding["members"].as_array();
            binding["role"] == OBJECT_ADMIN
                && members.is_some_and(|members| members.iter().any(|member| member == principal))
        })
    }

    /// Answers a request of Cloud Storage's XML API, `/<bucket>/<object>`: a bucket's listing,
    /// and an object written whole or in parts, copied, read whole or in a range, and deleted.
    pub(super) fn xml(&mut self, request: &http::Request<Bytes>) -> http::Response<Bytes> {
        let path = request.uri().path().trim_start_matches('/');
        let (bucket, object) = path.split_once('/').unwrap_or((path, ""));
        let decoded = |part: &str| percent_decode_str(part).decode_utf8_lossy().into_owned();
        let (bucket, object) = (decoded(bucket), decoded(object));
        if !self.buckets.contains_key(&bucket) {
            return failed(StatusCode::NOT_FOUND, "NoSuchBucket");
        }
        if !self.grants(request, &bucket) {
            return failed(StatusCode::FORBIDDEN, "AccessDenied");
        }
        let query = query(request);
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
                let id = format!("upload-{}", self.parts.len() + self.uploaded.len());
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
                self.uploaded.push((object.clone(), content.clone()));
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
                        let held = self.objects.get(&(from.to_owned(), name.to_owned()));
                        let Some(held) = held.cloned() else {
                            return failed(StatusCode::NOT_FOUND, "NoSuchKey");
                        };
                        held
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

    /// Answers the listing of each object of `bucket` whose name begins with `prefix`.
    fn listing(&self, bucket: &str, prefix: &str) -> http::Response<Bytes> {
        let contents: Vec<Listed> = (self.objects.iter())
            .filter(|((held, name), _)| held == bucket && name.starts_with(prefix))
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

    /// Answers a read of the object `key`: whole, or the range `request` names.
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

/// Returns the claims of `assertion` where it is a JWT whose header states RS256 and whose
/// signature the public key of [`SERVICE_ACCOUNT_KEY`] verifies.
fn signed(assertion: &str) -> Option<Value> {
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
    let der = PrivatePkcs8KeyDer::from_pem_slice(SERVICE_ACCOUNT_KEY.as_bytes())
        .expect("the service account's key is PKCS #8 PEM");
    let pair = RsaKeyPair::from_pkcs8(der.secret_pkcs8_der()).expect("an RSA key");
    let public = UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, pair.public_key().as_ref());
    let signed = format!("{header}.{claims}");
    public
        .verify(signed.as_bytes(), &decoded(signature)?)
        .ok()?;
    read(claims)
}

/// Returns the subject of `token` where `provider` admits it for `audience`: a JWT whose key
/// its JWKS holds by the token's `kid`, whose ES256 signature that key verifies, whose issuer is
/// the provider's, and whose audience is `audience`.
fn admitted(provider: &Value, audience: &str, token: &str) -> Option<String> {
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
    (verified.is_ok() && named && issued).then(|| claims["sub"].as_str().map(str::to_owned))?
}
