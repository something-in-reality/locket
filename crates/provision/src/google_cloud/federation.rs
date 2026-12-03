//! Workload Identity Federation, by which a host writes to its buckets with a key it derives and
//! no key Google makes: per project the workload identity pool `locket-<locket>`, and per bucket
//! `<host>-<name>` an OIDC provider of that pool that admits a token signed by the host's P-256
//! key of the bucket's name ([`identity::Seed::p256_key`]), whose public key `deploy` uploads as
//! the provider's JWKS, and whose subject the bucket grants its role.
//!
//! [`token`] is the one place a token is made: ES256, its key id and subject the provider's id,
//! its issuer [`ISSUER`], its audience the provider's full name ([`audience`]), valid for
//! [`LIFETIME`]. Google's STS exchanges it for an access token of the federated principal
//! `principal://iam.googleapis.com/projects/<number>/locations/global/workloadIdentityPools/<pool>/subject/<subject>`
//! ([`principal`]). A provider admits only its own subject (its attribute condition), so a host's
//! key of one bucket grants nothing of another's, nor of another host's.
//!
//! A pool is marked as the locket's by its description, `locket <id>`; a provider as the host's,
//! `locket <id> <host>`. Google keeps a deleted pool or provider's id for 30 days, so locket never
//! deletes either: one nothing declares is disabled, and declared again enabled.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::{SignedDuration, Timestamp};
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::google;
use crate::http::{self, Answer, Api, Call, Failure};
use crate::kind::{Effects, Exists, Info, Removal, Step};
use crate::mark;
use crate::plan::{Fields, Listed};
use crate::resource::Kind as ResourceKind;

use super::{Client, Kind, Locket};

/// The issuer of every token, which a provider takes as its own and never fetches: it reads the
/// keys from its JWKS.
pub const ISSUER: &str = "https://locket.invalid";

/// How long a token is valid: Google's STS takes a token issued in the last 24 hours, and its
/// documentation asks for one that expires within 6.
pub const LIFETIME: SignedDuration = SignedDuration::from_hours(1);

/// What the plan knows of a pool and a provider: disabled where nothing declares it.
const ARCHIVED: Removal = Removal::Archive {
    field: DISABLED,
    past: "disabled",
};

/// What the plan knows of the locket's pool in a project.
pub(super) const POOL: Info = Info {
    exists: Exists::OnRequest(ARCHIVED),
    effects: Effects {
        remove: "its providers admit no token",
        ..Effects::PLAIN
    },
    ..Info::new(Step::Pool)
};

/// What the plan knows of a bucket's provider.
pub(super) const PROVIDER: Info = Info {
    exists: Exists::OnRequest(ARCHIVED),
    effects: Effects {
        remove: "its host's token is admitted no longer",
        ..Effects::PLAIN
    },
    ..Info::new(Step::Provider)
};

/// A pool's and a provider's fields: whether it is disabled; and a provider's issuer, its JWKS
/// as JSON text, and its attribute condition.
pub(super) const DISABLED: &str = "disabled";
pub(super) const ISSUER_URI: &str = "issuer";
pub(super) const JWKS: &str = "jwks";
pub(super) const CONDITION: &str = "condition";

/// The shortest and longest id of a pool and of a provider IAM takes.
const IDS: std::ops::RangeInclusive<usize> = 4..=32;

/// How often a creation or update's operation is read until it is done.
const POLL: Duration = Duration::from_secs(2);

/// Returns the full name of the provider `provider` of the pool `pool` in the project numbered
/// `number`: the audience of its tokens, and of the STS exchange.
#[must_use]
pub fn audience(number: u64, pool: &str, provider: &str) -> String {
    format!(
        "//iam.googleapis.com/projects/{number}/locations/global/workloadIdentityPools/{pool}/providers/{provider}"
    )
}

/// Returns the principal of the subject `subject` of the pool `pool` in the project numbered
/// `number`, the member a bucket grants its role.
#[must_use]
pub fn principal(number: u64, pool: &str, subject: &str) -> String {
    format!(
        "principal://iam.googleapis.com/projects/{number}/locations/global/workloadIdentityPools/{pool}/subject/{subject}"
    )
}

/// Returns the JWKS of `key`, the one key of the provider `subject`, as JSON text: an EC key of
/// P-256 for ES256 (RFC 7517, RFC 7518), its key id the subject.
#[must_use]
pub fn jwks(key: &VerifyingKey, subject: &str) -> String {
    let point = key.to_sec1_point(false);
    let coordinate = |bytes: Option<&[u8]>| URL_SAFE_NO_PAD.encode(bytes.unwrap_or_default());
    json!({ "keys": [{
        "kty": "EC",
        "crv": "P-256",
        "x": coordinate(point.x().map(|x| x.as_slice())),
        "y": coordinate(point.y().map(|y| y.as_slice())),
        "alg": "ES256",
        "use": "sig",
        "kid": subject,
    }] })
    .to_string()
}

/// Returns a token of `subject` for `audience`, signed with `key` at `now`: a JWT (RFC 7519),
/// ES256, its key id the subject, issued by [`ISSUER`] at `now` and expiring [`LIFETIME`] later.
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

/// Returns the attribute condition of the provider `subject`: it admits that subject alone.
pub(super) fn condition(subject: &str) -> String {
    format!("assertion.sub == '{subject}'")
}

/// Returns why IAM would refuse `id` as a pool's or a provider's: one of fewer than 4 or more
/// than 32 characters, or starting `gcp-`.
pub(super) fn refused(what: &str, id: &str) -> Option<String> {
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

impl Locket {
    /// Returns the id of the locket's pool in a project: `locket-<name>`.
    pub(super) fn pool(&self) -> String {
        format!("locket-{}", self.name)
    }
}

/// IAM's API: an error answer's message is Google's ([`google::message`]).
pub(super) struct Iam;

impl Api for Iam {
    fn message(body: &[u8]) -> Option<String> {
        google::message(body)
    }
}

/// A pool or a provider as IAM lists it: its full name, ending in its id, its description, and
/// whether it is disabled; and a provider's attribute condition and OIDC settings.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Held {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    disabled: bool,
    #[serde(default)]
    attribute_condition: Option<String>,
    #[serde(default)]
    oidc: Option<Oidc>,
}

impl Answer for Held {
    const IGNORED: &'static [&'static str] = &[
        "displayName",
        "state",
        "expireTime",
        "mode",
        "attributeMapping",
    ];

    fn ignore(value: &mut Json) {
        http::without(value, Self::IGNORED);
        if let Some(oidc) = value.get_mut("oidc") {
            Oidc::ignore(oidc);
        }
    }
}

/// A provider's OIDC settings: its issuer and its JWKS.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Oidc {
    #[serde(default)]
    issuer_uri: Option<String>,
    #[serde(default)]
    jwks_json: Option<String>,
}

impl Answer for Oidc {
    const IGNORED: &'static [&'static str] = &["allowedAudiences"];
}

impl Held {
    /// Returns its id: the last segment of its name.
    fn id(&self) -> &str {
        self.name.rsplit('/').next().unwrap_or(&self.name)
    }

    /// Returns the number of the project it is in: the segment after `projects/` of its name.
    fn number(&self) -> Option<u64> {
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

impl Answer for Operation {
    const IGNORED: &'static [&'static str] = &["metadata", "response"];
}

/// An operation's error.
#[derive(Debug, Deserialize)]
struct Status {
    #[serde(default)]
    message: String,
}

impl Answer for Status {
    const IGNORED: &'static [&'static str] = &["code", "details"];
}

/// The locket's pool in a project as a read finds it: listed, with the project's number.
pub(super) struct Pool {
    pub(super) listed: Listed,
    pub(super) number: Option<u64>,
}

impl Client<'_> {
    /// Returns `path` of IAM's API.
    pub(super) fn iam(&self, path: &str) -> String {
        format!("{}{path}", self.iam)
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

    /// Returns `request`'s answer from IAM, once the operation it starts is done.
    async fn operated(&self, request: reqwest::RequestBuilder) -> Call<()> {
        let request = self.authorized(request).await?;
        let (mut operation, _): (Operation, _) = http::call::<Iam, _>(request).await?;
        while !operation.done {
            tokio::time::sleep(POLL).await;
            let request = self.http.get(self.iam(&format!("v1/{}", operation.name)));
            let request = self.authorized(request).await?;
            (operation, _) = http::call::<Iam, _>(request).await?;
        }
        match operation.error {
            Some(error) => Err(Failure::Refused(error.message)),
            None => Ok(()),
        }
    }

    /// Returns the locket's pool in the project, when it holds it, with its providers.
    pub(super) async fn pool(&self) -> Call<(Option<Pool>, Vec<Listed>)> {
        let request = self
            .authorized(self.http.get(self.iam(&self.pools(None))))
            .await?;
        let (pools, _): (Vec<Held>, _) = google::list::<Iam, _>(request).await?;
        let mark = self.locket.mark();
        let pool = pools.into_iter().find(|pool| {
            pool.id() == self.locket.pool() && pool.description.as_deref() == Some(mark.as_str())
        });
        let Some(pool) = pool else {
            return Ok((None, Vec::new()));
        };
        let listed = Listed {
            kind: ResourceKind::GoogleCloud(Kind::Pool),
            id: pool.id().to_owned(),
            fields: Fields::from([(String::from(DISABLED), Json::from(pool.disabled))]),
        };
        let providers = self.providers().await?;
        let pool = Pool {
            listed,
            number: pool.number(),
        };
        Ok((Some(pool), providers))
    }

    /// Returns each provider of the locket's pool marked as a host's of the locket.
    async fn providers(&self) -> Call<Vec<Listed>> {
        let url = self.iam(&format!(
            "{}/providers",
            self.pools(Some(&self.locket.pool()))
        ));
        let request = self.authorized(self.http.get(url)).await?;
        let (providers, _): (Vec<Held>, _) = google::list::<Iam, _>(request).await?;
        Ok(providers
            .into_iter()
            .filter_map(|provider| self.provider_listed(provider))
            .collect())
    }

    /// Returns `provider` as the plan holds it, when it is marked as a host's of the locket.
    fn provider_listed(&self, provider: Held) -> Option<Listed> {
        let (id, host) = provider.description.as_deref().and_then(mark::marked)?;
        let host = host.filter(|_| id == self.locket.id)?;
        let name = provider.id().strip_prefix(host)?.strip_prefix('-')?;
        let oidc = provider.oidc.as_ref();
        Some(Listed {
            kind: ResourceKind::GoogleCloud(Kind::Provider {
                host: host.to_owned(),
                name: name.to_owned(),
            }),
            id: provider.id().to_owned(),
            fields: Fields::from([
                (String::from(DISABLED), Json::from(provider.disabled)),
                (
                    String::from(ISSUER_URI),
                    Json::from(oidc.and_then(|oidc| oidc.issuer_uri.clone())),
                ),
                (
                    String::from(JWKS),
                    Json::from(oidc.and_then(|oidc| oidc.jwks_json.clone())),
                ),
                (
                    String::from(CONDITION),
                    Json::from(provider.attribute_condition.clone()),
                ),
            ]),
        })
    }

    /// Creates the locket's pool, marked as the locket's.
    pub(super) async fn create_pool(&self) -> Call<Listed> {
        let pool = self.locket.pool();
        let body = json!({ "displayName": pool, "description": self.locket.mark() });
        let request = self
            .http
            .post(self.iam(&self.pools(None)))
            .query(&[("workloadIdentityPoolId", &pool)])
            .json(&body);
        self.operated(request)
            .await
            .map_err(|failure| failure.context(&format!("failed to create pool `{pool}`")))?;
        Ok(Listed {
            kind: ResourceKind::GoogleCloud(Kind::Pool),
            id: pool.clone(),
            fields: Fields::from([(String::from(DISABLED), Json::from(false))]),
        })
    }

    /// Sets the locket's pool disabled as `fields` state.
    pub(super) async fn update_pool(&self, fields: &Fields<Json>) -> Call<Listed> {
        let pool = self.locket.pool();
        let disabled = fields
            .get(DISABLED)
            .and_then(Json::as_bool)
            .unwrap_or(false);
        let request = self
            .http
            .patch(self.iam(&self.pools(Some(&pool))))
            .query(&[("updateMask", DISABLED)])
            .json(&json!({ DISABLED: disabled }));
        self.operated(request).await?;
        Ok(Listed {
            kind: ResourceKind::GoogleCloud(Kind::Pool),
            id: pool.to_owned(),
            fields: Fields::from([(String::from(DISABLED), Json::from(disabled))]),
        })
    }

    /// Returns the path of `host`'s provider `name`.
    fn provider(&self, host: &str, name: &str) -> String {
        let pool = self.pools(Some(&self.locket.pool()));
        format!("{pool}/providers/{host}-{name}")
    }

    /// Creates `host`'s provider of its bucket `name` with `fields`, marked as the host's: it
    /// maps a token's subject to the principal's.
    pub(super) async fn create_provider(
        &self,
        host: &str,
        name: &str,
        fields: &Fields<Json>,
    ) -> Call<Listed> {
        let id = format!("{host}-{name}");
        let text = |field: &str| fields.get(field).and_then(Json::as_str).unwrap_or_default();
        let body = json!({
            "displayName": id,
            "description": mark::host(&self.locket.id, host),
            "disabled": fields.get(DISABLED).and_then(Json::as_bool).unwrap_or(false),
            "attributeMapping": { "google.subject": "assertion.sub" },
            "attributeCondition": text(CONDITION),
            "oidc": { "issuerUri": text(ISSUER_URI), "jwksJson": text(JWKS) },
        });
        let pool = self.pools(Some(&self.locket.pool()));
        let request = self
            .http
            .post(self.iam(&format!("{pool}/providers")))
            .query(&[("workloadIdentityPoolProviderId", &id)])
            .json(&body);
        self.operated(request)
            .await
            .map_err(|failure| failure.context(&format!("failed to create provider `{id}`")))?;
        self.read_provider(host, name).await
    }

    /// Sets `host`'s provider of its bucket `name` to the fields of `fields` that differ.
    pub(super) async fn update_provider(
        &self,
        host: &str,
        name: &str,
        fields: &Fields<Json>,
    ) -> Call<Listed> {
        let mut body = json!({});
        let mut mask = Vec::new();
        for (field, value) in fields {
            let path = match field.as_str() {
                DISABLED => DISABLED,
                CONDITION => "attributeCondition",
                ISSUER_URI => "oidc.issuerUri",
                JWKS => "oidc.jwksJson",
                _ => continue,
            };
            match path.split_once('.') {
                Some((parent, child)) => body[parent][child] = value.clone(),
                None => body[path] = value.clone(),
            }
            mask.push(path);
        }
        let request = self
            .http
            .patch(self.iam(&self.provider(host, name)))
            .query(&[("updateMask", mask.join(","))])
            .json(&body);
        self.operated(request).await?;
        self.read_provider(host, name).await
    }

    /// Returns `host`'s provider of its bucket `name` as the plan holds it.
    async fn read_provider(&self, host: &str, name: &str) -> Call<Listed> {
        let request = self.http.get(self.iam(&self.provider(host, name)));
        let request = self.authorized(request).await?;
        let (provider, _): (Held, _) = http::call::<Iam, _>(request).await?;
        let id = provider.id().to_owned();
        self.provider_listed(provider)
            .ok_or_else(|| Failure::Refused(format!("provider `{id}` is not the locket's")))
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
        let jwks: Json =
            serde_json::from_str(&jwks(key.verifying_key(), "laptop-backup")).expect("the JWKS");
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
