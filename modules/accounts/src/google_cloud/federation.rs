//! Workload Identity Federation, by which a host writes to its buckets with a key it derives and
//! no key Google makes: per project the workload identity pool `locket-<locket>`, and per bucket
//! `<host>-<name>` an OIDC provider of that pool that admits a token signed by the host's P-256
//! key of the bucket's name ([`identity::Seed::p256_key`]), whose public key `deploy` uploads as
//! the provider's JWKS, and whose subject the bucket grants its role.
//!
//! [`token`] is the one place a token is made: ES256, its key id and subject the provider's id, its
//! issuer [`ISSUER`], its audience the provider's full name, valid for [`LIFETIME`]. Google's STS
//! exchanges it for an access token of the federated principal
//! `principal://iam.googleapis.com/projects/<number>/locations/global/workloadIdentityPools/<pool>/subject/<subject>`
//! ([`principal`]). A provider admits only its own subject (its attribute condition), so a host's
//! key of one bucket grants nothing of another's, nor of another host's.
//!
//! Pools and providers go through IAM's JSON API over locket's client, which no Google SDK covers,
//! each request carrying the service account's token.
//!
//! A pool is marked as the locket's by its description, `locket <id>`; a provider as the host's,
//! `locket <id> <host>`. Google keeps a deleted pool or provider's id for 30 days, so locket never
//! deletes either: one nothing declares is disabled, and declared again enabled.

use std::fmt;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use google_cloud_auth::credentials::CacheableResource;
use jiff::{SignedDuration, Timestamp};
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use reqwest::RequestBuilder;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::http::{self, Api, Call, Cause, Failure, Refusal};

use crate::mark;

use super::Client;

/// The issuer of every token, which a provider takes as its own and never fetches: it reads the
/// keys from its JWKS.
pub(crate) const ISSUER: &str = "https://locket.invalid";

/// How long a token is valid: Google's STS takes a token issued in the last 24 hours, and its
/// documentation asks for one that expires within 6.
pub const LIFETIME: SignedDuration = SignedDuration::from_hours(1);

/// The shortest and longest id of a pool and of a provider IAM takes.
const IDS: std::ops::RangeInclusive<usize> = 4..=32;

/// How often a creation or update's operation is read until it is done.
const POLL: Duration = Duration::from_secs(2);

/// Returns the full name of the provider `provider` of the pool `pool` in the project numbered
/// `number`: the audience of its tokens, and of the STS exchange, as `nix/module.nix` writes it.
#[cfg(test)]
fn audience(number: u64, pool: &str, provider: &str) -> String {
    format!(
        "//iam.googleapis.com/projects/{number}/locations/global/workloadIdentityPools/{pool}/providers/{provider}"
    )
}

/// Returns the principal of the subject `subject` of the pool `pool` in the project numbered
/// `number`, the member a bucket grants its role.
#[must_use]
pub(crate) fn principal(number: u64, pool: &str, subject: &str) -> String {
    format!(
        "principal://iam.googleapis.com/projects/{number}/locations/global/workloadIdentityPools/{pool}/subject/{subject}"
    )
}

/// A JWK Set (RFC 7517 §5), as a provider holds one: its text parsed, so two texts of the same
/// keys, however Google spaces and orders their members, are equal. Displayed as compact JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Jwks {
    /// Its keys.
    pub(crate) keys: Vec<Jwk>,
}

/// An elliptic curve public key of a JWK Set (RFC 7517 §4, RFC 7518 §6.2.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Jwk {
    /// Its algorithm.
    pub(crate) alg: String,
    /// Its curve.
    pub(crate) crv: String,
    /// Its key id.
    pub(crate) kid: String,
    /// Its key type.
    pub(crate) kty: String,
    /// Its use.
    #[serde(rename = "use")]
    pub(crate) use_: String,
    /// Its point's x coordinate, base64url.
    pub(crate) x: String,
    /// Its point's y coordinate, base64url.
    pub(crate) y: String,
}

impl fmt::Display for Jwks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = serde_json::to_string(self).map_err(|_| fmt::Error)?;
        f.write_str(&text)
    }
}

/// Returns the JWK Set of `key`, the one key of the provider `subject`: an EC key of P-256 for
/// ES256, its key id the subject.
#[must_use]
pub(crate) fn jwks(key: &VerifyingKey, subject: &str) -> Jwks {
    let point = key.to_sec1_point(false);
    let coordinate = |bytes: Option<&[u8]>| URL_SAFE_NO_PAD.encode(bytes.unwrap_or_default());
    Jwks {
        keys: vec![Jwk {
            alg: String::from("ES256"),
            crv: String::from("P-256"),
            kid: subject.to_owned(),
            kty: String::from("EC"),
            use_: String::from("sig"),
            x: coordinate(point.x().map(|x| x.as_slice())),
            y: coordinate(point.y().map(|y| y.as_slice())),
        }],
    }
}

/// Returns a token of `subject` for `audience`, signed with `key` at `now`: a JWT (RFC 7519),
/// ES256, its key id the subject, issued by `ISSUER` at `now` and expiring [`LIFETIME`] later.
#[must_use]
pub fn token(key: &SigningKey, subject: &str, audience: &str, now: Timestamp) -> String {
    let header = json!({ "alg": "ES256", "typ": "JWT", "kid": subject });
    let issued = now.as_second();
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

/// Returns the subject of `host`'s bucket `name`, and the id of its provider: `<host>-<name>`.
pub(crate) fn subject(host: &str, name: &str) -> String {
    format!("{host}-{name}")
}

/// Returns the attribute condition of the provider `subject`: it admits that subject alone.
pub(super) fn condition(subject: &str) -> String {
    format!("assertion.sub == '{subject}'")
}

/// Returns why IAM would refuse `id` as a pool's or a provider's: one of fewer than 4 or more
/// than 32 characters, or starting `gcp-`.
pub(crate) fn refused(what: &str, id: &str) -> Option<String> {
    if !IDS.contains(&id.len()) {
        return Some(format!(
            "its {what} `{id}` is not of {} to {} characters",
            IDS.start(),
            IDS.end()
        ));
    }
    id.starts_with("gcp-")
        .then(|| format!("its {what} `{id}` starts `gcp-`, which Google reserves"))
}

/// IAM's API: an error answer's message is its `error.message`.
struct Iam;

impl Api for Iam {
    fn message(body: &[u8]) -> Option<String> {
        let body: Json = serde_json::from_slice(body).ok()?;
        body["error"]["message"].as_str().map(str::to_owned)
    }
}

/// A page of a list of pools or of providers: its items and the next page's token.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page<T> {
    #[serde(
        default = "Vec::new",
        alias = "workloadIdentityPools",
        alias = "workloadIdentityPoolProviders"
    )]
    items: Vec<T>,
    #[serde(default)]
    next_page_token: Option<String>,
}

/// A pool or a provider as IAM lists it: its full name, ending in its id, its description, and
/// whether it is disabled; and a provider's attribute condition and OIDC settings.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Held {
    pub(super) name: String,
    #[serde(default)]
    pub(super) description: Option<String>,
    #[serde(default)]
    pub(super) disabled: bool,
    #[serde(default)]
    pub(super) attribute_condition: Option<String>,
    #[serde(default)]
    pub(super) oidc: Option<Oidc>,
}

/// A provider's OIDC settings: its issuer and its JWKS.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Oidc {
    #[serde(default)]
    pub(super) issuer_uri: Option<String>,
    #[serde(default)]
    pub(super) jwks_json: Option<String>,
}

impl Held {
    /// Returns its id: the last segment of its name.
    pub(super) fn id(&self) -> &str {
        self.name.rsplit('/').next().unwrap_or(&self.name)
    }

    /// Returns the number of the project it is in: the segment after `projects/` of its name.
    pub(super) fn number(&self) -> Option<u64> {
        let mut segments = self.name.split('/');
        segments.find(|segment| *segment == "projects")?;
        segments.next()?.parse().ok()
    }
}

/// A long-running operation of IAM: its name, and once done, its error, when it failed.
#[derive(Debug, Deserialize)]
struct Operation {
    name: String,
    #[serde(default)]
    done: bool,
    #[serde(default)]
    error: Option<Status>,
}

/// An operation's error.
#[derive(Debug, Deserialize)]
struct Status {
    #[serde(default)]
    message: String,
}

/// What a provider is set to: whether it is disabled, its issuer, its JWK Set, and its attribute
/// condition.
pub(super) struct Settings<'a> {
    pub(super) disabled: bool,
    pub(super) issuer: &'a str,
    pub(super) jwks: Option<&'a Jwks>,
    pub(super) condition: &'a str,
}

impl Settings<'_> {
    /// Returns its JWK Set as the JSON text a provider takes; empty for none.
    fn jwks_json(&self) -> String {
        self.jwks.map(Jwks::to_string).unwrap_or_default()
    }
}

impl Client {
    /// Returns `request` with the service account's token.
    async fn authorized(&self, request: RequestBuilder) -> Call<RequestBuilder> {
        let headers = self
            .credentials
            .headers(::http::Extensions::new())
            .await
            .map_err(|error| {
                Failure::Refused(Refusal::Authenticate {
                    source: Cause::new(error),
                })
            })?;
        Ok(match headers {
            CacheableResource::New { data, .. } => request.headers(data),
            CacheableResource::NotModified => request,
        })
    }

    /// Returns IAM's answer to a GET of `path` as `T`.
    async fn get<T: DeserializeOwned>(&self, path: &str) -> Call<T> {
        let request = self.http.get(format!("{}{path}", self.iam));
        http::call::<Iam, T>(self.authorized(request).await?).await
    }

    /// Returns every item of the list at `path`, page by page.
    async fn list<T: DeserializeOwned>(&self, path: &str) -> Call<Vec<T>> {
        let mut items = Vec::new();
        let mut next: Option<String> = None;
        loop {
            let page = match &next {
                Some(token) => format!("{path}?pageToken={token}"),
                None => path.to_owned(),
            };
            let page: Page<T> = self.get(&page).await?;
            items.extend(page.items);
            next = page.next_page_token.filter(|token| !token.is_empty());
            if next.is_none() {
                return Ok(items);
            }
        }
    }

    /// Returns `request`, of `method` to `path` of IAM's API with `query` and the JSON `body`.
    fn iam(
        &self,
        method: reqwest::Method,
        path: &str,
        query: &[(&str, &str)],
        body: &Json,
    ) -> RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.iam))
            .query(query)
            .json(body)
    }

    /// Returns the path of the locket's pool, or of the collection of pools with `None`.
    fn pools(&self, pool: Option<&str>) -> String {
        let pools = format!(
            "v1/projects/{}/locations/global/workloadIdentityPools",
            self.project
        );
        match pool {
            Some(pool) => format!("{pools}/{pool}"),
            None => pools,
        }
    }

    /// Returns the path of the provider `id` of the locket's pool, or of its providers with
    /// `None`.
    fn providers(&self, id: Option<&str>) -> String {
        let providers = format!("{}/providers", self.pools(Some(&self.locket.pool())));
        match id {
            Some(id) => format!("{providers}/{id}"),
            None => providers,
        }
    }

    /// Waits for the operation `request` starts to its end, and fails with its error.
    async fn operated(&self, request: RequestBuilder) -> Call<()> {
        let request = self.authorized(request).await?;
        let mut operation: Operation = http::call::<Iam, _>(request).await?;
        while !operation.done {
            tokio::time::sleep(POLL).await;
            operation = self.get(&format!("v1/{}", operation.name)).await?;
        }
        match operation.error {
            Some(error) => Err(Failure::Refused(Refusal::Answered(error.message))),
            None => Ok(()),
        }
    }

    /// Returns the pool of the locket's pool's id, whoever marks it, as the current observe read
    /// it.
    async fn pool_at_id(&self) -> Call<Option<Held>> {
        let read = self.read();
        let pool = read.pool.get_or_try_init(|| async {
            let pools: Vec<Held> = self.list(&self.pools(None)).await?;
            Ok::<_, Failure>(
                pools
                    .into_iter()
                    .find(|pool| pool.id() == self.locket.pool()),
            )
        });
        Ok(pool.await?.clone())
    }

    /// Returns the locket's pool, when the project holds it marked the locket's.
    pub(super) async fn read_pool(&self) -> Call<Option<Held>> {
        let mark = self.locket.mark();
        let pool = self.pool_at_id().await?;
        Ok(pool.filter(|pool| pool.description.as_deref() == Some(&mark)))
    }

    /// Returns the id of the locket another pool of the locket's pool's id is marked as, where
    /// the project holds one.
    pub(super) async fn foreign_pool(&self) -> Call<Option<String>> {
        let pool = self.pool_at_id().await?;
        Ok(pool.and_then(|held| {
            let marked = held.description.as_deref().and_then(mark::id)?;
            (marked != self.locket.id).then(|| marked.to_owned())
        }))
    }

    /// Returns each provider of the locket's pool.
    pub(super) async fn list_providers(&self) -> Call<Vec<Held>> {
        self.list(&self.providers(None)).await
    }

    /// Creates the locket's pool, marked the locket's, and returns it as IAM holds it.
    pub(super) async fn create_pool(&self) -> Call<Held> {
        let pool = self.locket.pool();
        let body = json!({ "displayName": pool, "description": self.locket.mark() });
        let query = [("workloadIdentityPoolId", pool.as_str())];
        let request = self.iam(reqwest::Method::POST, &self.pools(None), &query, &body);
        self.operated(request)
            .await
            .map_err(|failure| failure.context(&format!("failed to create pool `{pool}`")))?;
        self.get(&self.pools(Some(&pool))).await
    }

    /// Sets the locket's pool disabled as `disabled` says, and returns it as IAM holds it.
    pub(super) async fn set_pool(&self, disabled: bool) -> Call<Held> {
        let pool = self.pools(Some(&self.locket.pool()));
        let body = json!({ "disabled": disabled });
        let request = self.iam(
            reqwest::Method::PATCH,
            &pool,
            &[("updateMask", "disabled")],
            &body,
        );
        self.operated(request).await?;
        self.get(&pool).await
    }

    /// Creates the provider `id` of `host`, marked the host's, as `settings`: it maps a token's
    /// subject to the principal's. Returns it as IAM holds it.
    pub(super) async fn create_provider(
        &self,
        id: &str,
        host: &str,
        settings: &Settings<'_>,
    ) -> Call<Held> {
        let body = json!({
            "displayName": id,
            "description": mark::host(&self.locket.id, host),
            "disabled": settings.disabled,
            "attributeMapping": { "google.subject": "assertion.sub" },
            "attributeCondition": settings.condition,
            "oidc": { "issuerUri": settings.issuer, "jwksJson": settings.jwks_json() },
        });
        let query = [("workloadIdentityPoolProviderId", id)];
        let request = self.iam(reqwest::Method::POST, &self.providers(None), &query, &body);
        self.operated(request)
            .await
            .map_err(|failure| failure.context(&format!("failed to create provider `{id}`")))?;
        self.get(&self.providers(Some(id))).await
    }

    /// Sets the provider `id` to `settings`, and returns it as IAM holds it.
    pub(super) async fn set_provider(&self, id: &str, settings: &Settings<'_>) -> Call<Held> {
        let body = json!({
            "disabled": settings.disabled,
            "attributeCondition": settings.condition,
            "oidc": { "issuerUri": settings.issuer, "jwksJson": settings.jwks_json() },
        });
        let mask = "disabled,attributeCondition,oidc.issuerUri,oidc.jwksJson";
        let path = self.providers(Some(id));
        let request = self.iam(
            reqwest::Method::PATCH,
            &path,
            &[("updateMask", mask)],
            &body,
        );
        self.operated(request).await?;
        self.get(&path).await
    }
}

#[cfg(test)]
mod tests {
    use p256::ecdsa::signature::Verifier as _;

    use super::*;

    /// The token's three parts, its header and claims as JSON.
    fn parts(token: &str) -> (Json, Json, Vec<u8>, &str) {
        let parts: Vec<&str> = token.split('.').collect();
        let [header, claims, signature] = parts[..] else {
            panic!("a token of three parts");
        };
        let decoded = |part: &str| URL_SAFE_NO_PAD.decode(part).expect("base64url");
        let json = |part: &str| serde_json::from_slice(&decoded(part)).expect("JSON");
        let signed = &token[..header.len() + 1 + claims.len()];
        (json(header), json(claims), decoded(signature), signed)
    }

    // A token is ES256, verifies against the public key the provider's JWKS holds, and claims
    // the issuer, the subject, the audience and an hour's validity from its issue.
    #[test]
    fn a_token_verifies_against_the_providers_key() {
        let seed = identity::Seed::<identity::Root>::generate()
            .child(&"dev".parse().expect("a name"))
            .child(&"laptop".parse().expect("a name"));
        let key = seed.p256_key("backup");
        let audience = audience(123_456_789_012, "dev", "laptop-backup");
        let now = Timestamp::from_second(1_800_000_000).expect("a time");
        let token = token(&key, "laptop-backup", &audience, now);
        let (header, claims, signature, signed) = parts(&token);
        assert_eq!(
            header,
            json!({ "alg": "ES256", "typ": "JWT", "kid": "laptop-backup" })
        );
        assert_eq!(
            claims,
            json!({
                "iss": ISSUER,
                "sub": "laptop-backup",
                "aud": "//iam.googleapis.com/projects/123456789012/locations/global/workloadIdentityPools/dev/providers/laptop-backup",
                "iat": 1_800_000_000,
                "exp": 1_800_003_600,
            })
        );
        let jwks =
            serde_json::to_value(jwks(key.verifying_key(), "laptop-backup")).expect("the JWKS");
        let published = &jwks["keys"][0];
        assert_eq!(published["kid"], "laptop-backup");
        let coordinate = |name: &str| {
            URL_SAFE_NO_PAD
                .decode(published[name].as_str().expect("a coordinate"))
                .expect("base64url")
        };
        let point = [vec![4], coordinate("x"), coordinate("y")].concat();
        let public = VerifyingKey::from_sec1_bytes(&point).expect("the published key");
        let signature = Signature::from_slice(&signature).expect("a fixed-size signature");
        assert!(public.verify(signed.as_bytes(), &signature).is_ok());
        let other = seed.p256_key("other");
        assert!(
            other
                .verifying_key()
                .verify(signed.as_bytes(), &signature)
                .is_err()
        );
        let tampered = signed.replacen('.', ".e30", 1);
        assert!(public.verify(tampered.as_bytes(), &signature).is_err());
    }

    // A provider admits its own subject alone.
    #[test]
    fn a_provider_admits_its_subject_alone() {
        assert_eq!(
            condition("laptop-backup"),
            "assertion.sub == 'laptop-backup'"
        );
    }
}
