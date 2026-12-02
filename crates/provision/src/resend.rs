//! `resend`: a sending domain, verified.
//!
//! An account is a sending domain a host of the locket states, `locket.resend.<domain>`, with
//! its region and the sealed secret that holds the API key, with full access, its account is
//! managed with ([`Sender`]); `accounts/` declares none
//! ([`Declaration::with_requirements`](crate::Declaration::with_requirements)). A domain no host
//! states any longer, which a host's previous system did, is an account that declares nothing,
//! so its domain is removed. A domain's region is fixed at its creation, so a change of it
//! replaces the domain. A domain is held to `verified`, which `partially_verified` and `partially_failed`
//! also meet: Resend holds a domain it sends from in either while one of its sending records, or
//! one of its features, is not verified. Verification runs asynchronously at Resend, so a create
//! asks for it once and returns, and an update of `status` asks again; neither waits for the
//! result.
//!
//! A read lists the team's domains as Resend pages them, `limit` domains `after` the last of the
//! page before, while a page says more remain, then reads the account's domain singly, which
//! holds the DNS records Resend requires of it: the domain's field `records`, each with its
//! type, its name relative to the domain, its value and an MX record's priority, which the zone
//! that contains the domain then holds.
//!
//! The reads go through the SDK's `send_raw` as JSON, holding a domain's status and region as
//! Resend states them: the SDK's `Domain` has a closed `DomainStatus`, which lacks Resend's
//! `temporary_failure`, so its typed read fails while a domain of the team is in that status.
//! Every call is sent again by the engine's retry ([`http::retry`]): after a rate limit, at the
//! wait Resend states, and after a lost or failed answer as its method allows.

use std::fmt;
use std::time::Duration;

use reqwest::Method;
use resend_rs::list_opts::ListOptions;
use resend_rs::types::{CreateDomainOptions, Region as Wire, VerifyDomainOptions};
use resend_rs::{Config, Error, Resend};
use secrecy::{ExposeSecret as _, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::dns::Type;
use crate::http::{self, Call, Failure, Pace, Unseen};
use crate::kind::{self, Effects, Info, Step};
use crate::plan::{Fields, Listed, Listing};
use crate::provider::Provider;
use crate::resource::Kind as ResourceKind;

/// Resend's API.
const API: &str = "https://api.resend.com/";

/// The domains one page of a list holds at most: Resend's maximum `limit`.
const PAGE: u8 = 100;

/// The field a domain holds its region in.
const REGION: &str = "region";

/// The field a domain holds its verification in.
const STATUS: &str = "status";

/// The field a domain holds the DNS records Resend requires of it in.
pub(crate) const RECORDS: &str = "records";

/// The records Resend requires of a new domain, by type and name relative to the domain, as its
/// documentation states them: its DKIM key, and the MX and SPF records of its `send` subdomain.
pub(crate) const REQUIRED: [(Type, &str); 3] = [
    (Type::Txt, "resend._domainkey"),
    (Type::Mx, "send"),
    (Type::Txt, "send"),
];

/// The status of a verified domain.
const VERIFIED: &str = "verified";

/// The statuses Resend holds a verified domain in: `verified`, and `partially_verified` and
/// `partially_failed`, in which one of two sending records, or one of sending and receiving, is
/// not verified.
const SETTLED: [&str; 3] = [VERIFIED, "partially_verified", "partially_failed"];

/// A Resend resource of the account's domain.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
pub enum Kind {
    /// The sending domain the account is.
    Domain,
}

impl kind::Kind for Kind {
    /// Returns what the plan and the pass know of the kind: a domain's region needs a new domain,
    /// whose DKIM key is new, and its update asks Resend to verify it, which Resend does after
    /// the call returns.
    fn info(&self) -> &'static Info {
        const DOMAIN: Info = Info {
            replaced_by: &[REGION],
            asynchronous: &[STATUS],
            effects: Effects {
                update: Some("asks Resend to verify it"),
                replace: "deletes it, then creates it with a new DKIM key, whose records the \
                          zone then holds",
                ..Effects::PLAIN
            },
            ..Info::new(Step::Domain)
        };
        match self {
            Kind::Domain => &DOMAIN,
        }
    }

    /// Returns whether `held`, the value of `field` Resend holds, agrees with `declared`: a
    /// declared `verified` status by any status of [`SETTLED`], and any other value by equality.
    fn agrees(&self, field: &str, held: Option<&Json>, declared: &Json) -> bool {
        match (field, declared.as_str()) {
            (STATUS, Some(VERIFIED)) => held
                .and_then(Json::as_str)
                .is_some_and(|status| SETTLED.contains(&status)),
            _ => held == Some(declared),
        }
    }
}

impl fmt::Display for Kind {
    /// Writes `domain`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Kind::Domain => f.write_str("domain"),
        }
    }
}

/// A sending domain as the locket's hosts declare it: where Resend sends its mail from while a
/// host states it, none once no host does, and the API key its account is managed with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Domain {
    /// Where Resend sends the domain's mail from; none for a domain no host states.
    pub(crate) region: Option<Region>,
    /// The API key.
    pub(crate) key: Key,
}

/// A Resend API key, opened.
#[derive(Debug, Clone)]
pub struct Key(pub SecretString);

impl PartialEq for Key {
    fn eq(&self, other: &Key) -> bool {
        self.0.expose_secret() == other.0.expose_secret()
    }
}

impl Eq for Key {}

/// A region Resend sends from.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, strum::Display,
)]
pub enum Region {
    /// North Virginia.
    #[serde(rename = "us-east-1")]
    #[strum(serialize = "us-east-1")]
    UsEast1,
    /// Ireland.
    #[serde(rename = "eu-west-1")]
    #[strum(serialize = "eu-west-1")]
    EuWest1,
    /// São Paulo.
    #[serde(rename = "sa-east-1")]
    #[strum(serialize = "sa-east-1")]
    SaEast1,
    /// Tokyo.
    #[serde(rename = "ap-northeast-1")]
    #[strum(serialize = "ap-northeast-1")]
    ApNortheast1,
}

/// A Resend domain a host sends from, as its `locket.resend.<domain>` states it: the region
/// Resend sends from, and the sealed secret of a module the host lists that holds the API key
/// `deploy` manages the domain with.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sender {
    /// Where Resend sends the domain's mail from.
    pub region: Region,
    /// The name of the sealed secret that holds the API key.
    pub key: protocol::process::SecretName,
}

impl Domain {
    /// Returns the resource the domain declares, with its declared fields: its region, and that
    /// it is verified; none of a domain no host states.
    pub(crate) fn resources(&self) -> Vec<(Kind, Fields<Json>)> {
        let Some(region) = self.region else {
            return Vec::new();
        };
        let fields = Fields::from([
            (String::from(REGION), Json::from(region.to_string())),
            (String::from(STATUS), Json::from(VERIFIED)),
        ]);
        vec![(Kind::Domain, fields)]
    }
}

/// A page of the list of domains, as Resend answers it.
#[derive(Debug, Deserialize)]
struct Domains {
    data: Vec<Summary>,
    has_more: bool,
}

impl http::Answer for Domains {
    const IGNORED: &'static [&'static str] = &["object"];

    fn ignore(value: &mut Json) {
        http::without(value, Self::IGNORED);
        if let Some(data) = value.get_mut("data") {
            <Vec<Summary>>::ignore(data);
        }
    }
}

/// A domain as Resend answers it: an element of the list, and the single read, which holds the
/// domain's records.
#[derive(Debug, Deserialize)]
struct Summary {
    id: String,
    name: String,
    status: String,
    region: String,
    records: Option<Vec<Record>>,
}

impl http::Answer for Summary {
    #[rustfmt::skip]
    const IGNORED: &'static [&'static str] = &[
        "object", "created_at", "capabilities", "open_tracking", "click_tracking",
        "tracking_subdomain",
    ];

    fn ignore(value: &mut Json) {
        http::without(value, Self::IGNORED);
        if let Some(records) = value.get_mut("records") {
            <Vec<Record>>::ignore(records);
        }
    }
}

/// A DNS record Resend requires of a domain: its type, its name relative to the domain, its
/// value, and an MX record's priority. Its verification is the domain's status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Record {
    pub(crate) r#type: String,
    pub(crate) name: String,
    pub(crate) value: String,
    /// The preference of an `MX` record.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) priority: Option<u16>,
}

impl http::Answer for Record {
    #[rustfmt::skip]
    const IGNORED: &'static [&'static str] = &[
        "record", "ttl", "routing_policy", "proxy_status", "status",
    ];
}

/// Returns the records a domain held as `listed` holds in its field `records`, as its read
/// lists them; none when it holds none.
pub(crate) fn records(listed: &Listed) -> Option<Vec<Record>> {
    serde_json::from_value(listed.fields.get(RECORDS)?.clone()).ok()
}

impl Summary {
    /// Returns the domain as the plan holds it: its region, its status and the records Resend
    /// requires of it.
    fn listing(self) -> Listing {
        let records = serde_json::to_value(self.records.unwrap_or_default()).unwrap_or_default();
        Listing {
            listed: vec![Listed {
                kind: ResourceKind::Resend(Kind::Domain),
                id: self.id,
                fields: Fields::from([
                    (String::from(REGION), Json::from(self.region)),
                    (String::from(STATUS), Json::from(self.status)),
                    (String::from(RECORDS), records),
                ]),
            }],
            ..Listing::default()
        }
    }
}

/// One account's client: its domain and the SDK over locket's `reqwest` client.
#[derive(Clone)]
pub(crate) struct Client {
    domain: String,
    sdk: Resend,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("resend::Client")
            .field("domain", &self.domain)
            .finish_non_exhaustive()
    }
}

/// Returns the failure of a non-success `status` with `message`, as [`Failure::answered`] reads
/// a status.
fn declined(status: u16, message: &str) -> Failure {
    Failure::answered(status, format!("{status}: {message}"))
}

/// Returns the failure an SDK error stands for.
fn failure(error: Error) -> Failure {
    use http::Attempt as _;
    match error {
        Error::Http(error) => Failure::sent(error),
        Error::Resend { status, error } => declined(status, &error.message),
        Error::Parse {
            status: Some(status),
            ..
        } => declined(status, "no message"),
        limit @ Error::RateLimit { .. } => Failure::Limited {
            after: limit.after(),
            message: String::from("429: too many requests"),
        },
        other => Failure::Unknown(other.to_string()),
    }
}

impl http::Attempt for Error {
    /// Returns the status Resend answered.
    fn status(&self) -> Option<u16> {
        Error::status(self)
    }

    /// Returns whether Resend answered that the key is rate limited; a 429 that names a quota is
    /// an [`Error::Resend`], which no wait ends.
    fn is_limited(&self) -> bool {
        matches!(self, Error::RateLimit { .. })
    }

    /// Returns the wait Resend's `ratelimit-reset` states.
    fn after(&self) -> Option<Duration> {
        match self {
            Error::RateLimit {
                ratelimit_reset, ..
            } => ratelimit_reset.map(Duration::from_secs),
            _ => None,
        }
    }

    /// Returns whether Resend answered that the object does not exist: a 404 or a 410.
    fn is_absent(&self) -> bool {
        matches!(Error::status(self), Some(404 | 410))
    }
}

/// Runs the SDK call `call`, a request of `method`, sent again as [`http::retry`] says.
async fn sent<T, F: Future<Output = resend_rs::Result<T>>>(
    method: &Method,
    call: impl Fn() -> F,
) -> Call<T> {
    http::retry(method, &Pace::default(), call)
        .await
        .map_err(failure)
}

impl Client {
    /// Returns the client of the domain `domain` with `token`.
    pub(crate) fn new(domain: &str, token: SecretString) -> Client {
        Client::at(domain, token, API)
    }

    /// Returns the client of the domain `domain` against the API at `api`.
    pub(crate) fn at(domain: &str, token: SecretString, api: &str) -> Client {
        let base = reqwest::Url::parse(api).expect("the API's address is a URL");
        let config = Config::builder(token.expose_secret())
            .base_url(base)
            .client(http::client())
            .build();
        Client {
            domain: domain.to_owned(),
            sdk: Resend::with_config(config),
        }
    }

    /// Returns the page of the team's domains `options` selects.
    async fn page<T: Sync>(&self, options: ListOptions<T>) -> Call<(Domains, Unseen)> {
        let answer = sent(&Method::GET, || {
            self.sdk
                .send_raw(Method::GET, "/domains", Some(&options), None::<()>, None)
        })
        .await?;
        http::read(answer)
            .map_err(|error| Failure::Unknown(format!("failed to read domains: {error}")))
    }

    /// Returns every domain of the team: a page of [`PAGE`] after the last of the page before,
    /// while Resend says more remain. A page that says so and names no domain past the last read
    /// fails the read.
    async fn list(&self) -> Call<(Vec<Summary>, Unseen)> {
        let mut domains = Vec::new();
        let mut unseen = Unseen::new();
        let mut after: Option<String> = None;
        loop {
            let options = ListOptions::default().with_limit(PAGE);
            let (page, seen) = match &after {
                Some(id) => self.page(options.list_after(id)).await?,
                None => self.page(options).await?,
            };
            unseen.extend(seen);
            let last = page.data.last().map(|domain| domain.id.clone());
            domains.extend(page.data);
            if !page.has_more {
                return Ok((domains, unseen));
            }
            match last {
                Some(last) if after.as_ref() != Some(&last) => after = Some(last),
                _ => {
                    return Err(Failure::Unknown(String::from(
                        "failed to read domains: Resend names no page after the last",
                    )));
                }
            }
        }
    }

    /// Returns the domain held as `id`, with its records.
    async fn get(&self, id: &str) -> Call<(Summary, Unseen)> {
        let path = format!("/domains/{id}");
        let answer = sent(&Method::GET, || {
            self.sdk
                .send_raw(Method::GET, &path, None::<()>, None::<()>, None)
        })
        .await?;
        http::read(answer).map_err(|error| {
            Failure::Unknown(format!("failed to read domain `{}`: {error}", self.domain))
        })
    }
}

impl Provider for Client {
    type Kind = Kind;

    fn kind(kind: &ResourceKind) -> Option<&Kind> {
        match kind {
            ResourceKind::Resend(kind) => Some(kind),
            _ => None,
        }
    }

    /// Lists the team's domains, and reads the account's domain singly, with its records.
    async fn read(&self, _: &[&Kind]) -> Call<Listing> {
        let (domains, unseen) = self.list().await?;
        let mut listing = Listing {
            unseen,
            ..Listing::default()
        };
        for held in domains.iter().filter(|held| held.name == self.domain) {
            let (domain, unseen) = self.get(&held.id).await?;
            listing.extend([Listing {
                unseen,
                ..domain.listing()
            }]);
        }
        Ok(listing)
    }

    /// Creates the domain `kind` in its declared region, asks Resend to verify it, and returns
    /// the domain Resend answers the create with. Resend verifies after the domain's records
    /// stand: a verification the request does not reach is asked again by the update the plan
    /// then holds.
    async fn create(&self, kind: &Kind, fields: &Fields<Json>) -> Call<Listed> {
        let Kind::Domain = kind;
        let name = &self.domain;
        let region: Wire = serde_json::from_value(fields.get(REGION).cloned().unwrap_or_default())
            .map_err(|_| {
                Failure::Refused(format!(
                    "invalid `region` of domain `{name}`: unsupported by Resend"
                ))
            })?;
        let created = sent(&Method::POST, || {
            self.sdk
                .domains
                .create(CreateDomainOptions::new(name).with_region(region.clone()))
        })
        .await?;
        let id: &str = created.id.as_ref();
        let _verification = sent(&Method::POST, || {
            self.sdk.domains.verify(id, VerifyDomainOptions::new())
        })
        .await;
        let region = serde_json::to_value(&created.region).unwrap_or_default();
        let status = serde_json::to_value(created.status).unwrap_or_default();
        Ok(Listed {
            kind: ResourceKind::Resend(Kind::Domain),
            id: id.to_owned(),
            fields: Fields::from([
                (String::from(REGION), region),
                (String::from(STATUS), status),
            ]),
        })
    }

    /// Asks Resend to verify the domain held as `held`, and returns it as held: Resend verifies
    /// after the call returns. `status` is the one field an update sets, as `region` is one only
    /// a new domain takes.
    async fn update(&self, _: &Kind, held: &Listed, _: &Fields<Json>) -> Call<Listed> {
        sent(&Method::POST, || {
            self.sdk
                .domains
                .verify(&held.id, VerifyDomainOptions::new())
        })
        .await?;
        Ok(held.clone())
    }

    /// Deletes the domain held as `id`.
    async fn delete(&self, _: &Kind, id: &str) -> Call<()> {
        sent(&Method::DELETE, || self.sdk.domains.delete(id))
            .await
            .map(drop)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::kind::Kind as _;
    use secrecy::SecretString;
    use serde_json::{Value as Json, json};
    use wiremock::matchers::{
        body_partial_json, header, method, path, query_param, query_param_is_missing,
    };
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{Client, Domain, Key, Kind, Region};
    use crate::http::Failure;
    use crate::plan::{Fields, Held, Listed, Listing, Plan};
    use crate::provider::Provider as _;
    use crate::resource::{Provider, Resource};

    const TOKEN: &str = "re_test";

    /// The domain declared in `region`, or no longer stated without one.
    fn domain(region: Option<Region>) -> Domain {
        Domain {
            region,
            key: Key(SecretString::from(TOKEN)),
        }
    }

    fn client(server: &MockServer) -> Client {
        Client::at("012.dev", SecretString::from(TOKEN), &server.uri())
    }

    /// Returns the domain Resend holds as `id`, as an update takes it.
    fn at(id: &str) -> Listed {
        Listed {
            kind: crate::Kind::Resend(Kind::Domain),
            id: id.into(),
            fields: Fields::new(),
        }
    }

    /// A domain as Resend answers a create: every field the SDK requires.
    fn created(id: &str, name: &str) -> Json {
        json!({
            "id": id, "name": name, "status": "not_started", "region": "ap-northeast-1",
            "created_at": "2026-01-01 00:00:00.000000+00",
            "capabilities": { "sending": "enabled", "receiving": "disabled" },
            "records": [],
        })
    }

    /// A domain as an element of Resend's list holds it: each member its reference documents.
    fn summary(id: &str, name: &str, status: &str) -> Json {
        json!({
            "id": id, "name": name, "status": status, "region": "eu-west-1",
            "created_at": "2026-01-01 00:00:00.000000+00",
            "open_tracking": true, "click_tracking": false,
            "capabilities": { "sending": "enabled", "receiving": "disabled" },
        })
    }

    /// A page of Resend's list of domains.
    fn page(has_more: bool, data: &[Json]) -> Json {
        json!({ "object": "list", "has_more": has_more, "data": data })
    }

    /// The domain `012.dev` as Resend's single read answers it, with its `records`.
    fn retrieved(status: &str, records: &Json) -> Json {
        let mut domain = summary("d-1", "012.dev", status);
        domain["object"] = json!("domain");
        domain["tracking_subdomain"] = json!("links");
        domain["records"] = records.clone();
        domain
    }

    /// The records of a domain: two verified, one pending and one not started.
    fn records() -> Json {
        json!([
            { "record": "SPF", "name": "send", "type": "MX", "ttl": "Auto",
              "status": "verified", "value": "feedback-smtp.eu-west-1.amazonses.com",
              "priority": 10 },
            { "record": "SPF", "name": "send", "type": "TXT", "ttl": "Auto",
              "status": "verified", "value": "v=spf1 include:amazonses.com ~all" },
            { "record": "DKIM", "name": "resend._domainkey", "type": "TXT", "ttl": "Auto",
              "status": "pending", "value": "p=MIGfMA0GCSqGSIb3DQEBAQUAA4GN" },
            { "record": "Tracking", "name": "links", "type": "CNAME", "ttl": "Auto",
              "status": "not_started", "value": "links1.resend-dns.com" },
        ])
    }

    /// Mounts the `list` Resend answers once, and the `domain` it answers the single read of
    /// `d-1` with, once.
    async fn serve(server: &MockServer, list: &Json, domain: &Json) {
        let bearer = format!("Bearer {TOKEN}");
        Mock::given(method("GET"))
            .and(path("/domains"))
            .and(header("authorization", bearer.as_str()))
            .and(query_param("limit", "100"))
            .and(query_param_is_missing("after"))
            .respond_with(ResponseTemplate::new(200).set_body_json(list))
            .expect(1)
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/domains/d-1"))
            .and(header("authorization", bearer.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(domain))
            .expect(1)
            .mount(server)
            .await;
    }

    /// Returns the word of the plan of the declared domain `012.dev` in `eu-west-1`, against
    /// Resend holding it in `eu-west-1` with `status`.
    fn word(status: &str) -> &'static str {
        let domain = domain(Some(Region::EuWest1));
        let resource = Resource {
            account: String::from("012.dev"),
            kind: crate::Kind::Resend(Kind::Domain),
        };
        let declared = BTreeMap::from([(resource, domain.resources().remove(0).1)]);
        let listed = Listed {
            fields: Fields::from([
                (String::from("region"), json!("eu-west-1")),
                (String::from("status"), json!(status)),
            ]),
            ..at("d-1")
        };
        let account = BTreeMap::from([(String::from("012.dev"), Ok(Listing::from(vec![listed])))]);
        let held = Held::from([(Provider::Resend, Ok(account))]);
        Plan::new(&declared, &held).entries()[0].word()
    }

    // A domain a host states is held to its region and verified; one no host states declares
    // nothing, so it is removed.
    #[test]
    fn a_domain_is_held_to_its_region_and_verified() {
        let lines: Vec<String> = domain(Some(Region::ApNortheast1))
            .resources()
            .iter()
            .map(|(kind, fields)| {
                format!("{kind} {}", serde_json::to_string(fields).expect("json"))
            })
            .collect();
        assert_eq!(
            lines,
            [r#"domain {"region":"ap-northeast-1","status":"verified"}"#]
        );
        assert!(domain(None).resources().is_empty());
    }

    #[test]
    fn only_the_region_replaces_a_domain() {
        assert!(Kind::Domain.info().replaces("region"));
        assert!(!Kind::Domain.info().replaces("status"));
    }

    // Each status Resend holds a verified domain in agrees with the declared `verified`; a status
    // still to settle, a failed one and one Resend does not name differ, as stated.
    #[test]
    fn a_verified_domain_agrees_in_every_status_resend_holds_it_verified_in() {
        let verified = json!("verified");
        let agrees = |status: &str| Kind::Domain.agrees("status", Some(&json!(status)), &verified);
        for status in ["verified", "partially_verified", "partially_failed"] {
            assert!(agrees(status), "{status}");
        }
        for status in [
            "not_started",
            "pending",
            "failed",
            "temporary_failure",
            "unheard_of",
        ] {
            assert!(!agrees(status), "{status}");
        }
        assert!(!Kind::Domain.agrees("status", None, &verified));
        let region = json!("eu-west-1");
        assert!(Kind::Domain.agrees("region", Some(&region), &region));
        assert!(!Kind::Domain.agrees("region", Some(&json!("us-east-1")), &region));
    }

    // A domain held `partially_verified` or `partially_failed` is planned unchanged; one still to
    // settle or failed is asked to verify, and a status Resend does not name is shown as held.
    #[test]
    fn a_domain_in_a_settled_status_is_unchanged_in_the_plan() {
        for status in ["verified", "partially_verified", "partially_failed"] {
            assert_eq!(word(status), "unchanged", "{status}");
        }
        for status in [
            "not_started",
            "pending",
            "failed",
            "temporary_failure",
            "unheard_of",
        ] {
            assert_eq!(word(status), "changes", "{status}");
        }
    }

    // One list, then the account's domain read singly: its region and status as Resend states
    // them, including a status the SDK's `DomainStatus` lacks, and the records it requires, each
    // relative to the domain; the team's other domain is not read, and every member Resend
    // documents is read or declared.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_domain_is_read_singly_after_the_list() {
        let server = MockServer::start().await;
        let list = page(
            false,
            &[
                summary("d-1", "012.dev", "temporary_failure"),
                summary("d-9", "other.dev", "verified"),
            ],
        );
        serve(&server, &list, &retrieved("temporary_failure", &records())).await;

        let listing = client(&server).read(&[]).await.expect("a read");
        assert!(listing.unseen.is_empty(), "{:?}", listing.unseen);
        assert_eq!(listing.listed.len(), 1);
        let listed = &listing.listed[0];
        assert_eq!(listed.id, "d-1");
        assert_eq!(listed.kind, crate::Kind::Resend(Kind::Domain));
        assert_eq!(
            serde_json::to_value(&listed.fields).expect("json"),
            json!({ "region": "eu-west-1", "status": "temporary_failure", "records": [
                { "type": "MX", "name": "send", "value": "feedback-smtp.eu-west-1.amazonses.com",
                  "priority": 10 },
                { "type": "TXT", "name": "send", "value": "v=spf1 include:amazonses.com ~all" },
                { "type": "TXT", "name": "resend._domainkey",
                  "value": "p=MIGfMA0GCSqGSIb3DQEBAQUAA4GN" },
                { "type": "CNAME", "name": "links", "value": "links1.resend-dns.com" },
            ] })
        );
        assert!(listing.notes.is_empty());
    }

    // A domain is listed once with its records; one the list does not name is held by no one.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_domain_is_listed_with_its_records() {
        let server = MockServer::start().await;
        let list = page(false, &[summary("d-1", "012.dev", "verified")]);
        let verified = json!([{
            "record": "DKIM", "name": "resend._domainkey", "type": "TXT", "ttl": "Auto",
            "status": "verified", "value": "p=MIGf",
        }]);
        serve(&server, &list, &retrieved("verified", &verified)).await;
        let listing = client(&server).read(&[]).await.expect("a read");
        assert_eq!(listing.listed.len(), 1);
        let records = super::records(&listing.listed[0]).map(|records| records.len());
        assert_eq!(records, Some(1));

        let other = MockServer::start().await;
        let list = page(false, &[summary("d-9", "other.dev", "verified")]);
        Mock::given(method("GET"))
            .and(path("/domains"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&list))
            .expect(1)
            .mount(&other)
            .await;
        let listing = client(&other).read(&[]).await.expect("a read");
        assert!(listing.listed.is_empty());
    }

    // A status or a member Resend does not name is read as stated, not failed: the status is held
    // and the member's path is noted.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_status_and_members_resend_adds_are_held_and_reported() {
        let server = MockServer::start().await;
        let mut element = summary("d-1", "012.dev", "unheard_of");
        element["flag"] = json!(true);
        let domain = retrieved(
            "unheard_of",
            &json!([{
                "record": "SPF", "name": "send", "type": "MX", "ttl": "Auto",
                "status": "unheard_of", "value": "feedback-smtp", "priority": 10, "weight": 1,
            }]),
        );
        serve(&server, &page(false, &[element]), &domain).await;
        let listing = client(&server).read(&[]).await.expect("a read");
        assert_eq!(
            listing.unseen.iter().collect::<Vec<_>>(),
            ["data[].flag", "records[].weight"]
        );
        assert_eq!(
            serde_json::to_value(&listing.listed[0].fields).expect("json"),
            json!({ "region": "eu-west-1", "status": "unheard_of", "records": [
                { "type": "MX", "name": "send", "value": "feedback-smtp", "priority": 10 },
            ] })
        );
    }

    // A list that says more remain is followed by `after` its last domain, to its end.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_list_with_more_is_followed_to_its_end() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/domains"))
            .and(query_param("limit", "100"))
            .and(query_param_is_missing("after"))
            .respond_with(ResponseTemplate::new(200).set_body_json(page(
                true,
                &[
                    summary("d-8", "a.dev", "verified"),
                    summary("d-9", "b.dev", "verified"),
                ],
            )))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/domains"))
            .and(query_param("limit", "100"))
            .and(query_param("after", "d-9"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(page(false, &[summary("d-1", "012.dev", "verified")])),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/domains/d-1"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(retrieved("verified", &json!([]))),
            )
            .expect(1)
            .mount(&server)
            .await;
        let listed = client(&server).read(&[]).await.expect("a read").listed;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "d-1");
    }

    // A list that says more remain and names none past the last read fails the read, rather than
    // reading a prefix or repeating the page.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_list_that_names_no_next_page_fails_plainly() {
        let empty = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/domains"))
            .respond_with(ResponseTemplate::new(200).set_body_json(page(true, &[])))
            .expect(1)
            .mount(&empty)
            .await;
        assert!(matches!(
            client(&empty).read(&[]).await,
            Err(Failure::Unknown(message)) if message.contains("names no page after the last")
        ));

        let repeated = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/domains"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(page(true, &[summary("d-9", "b.dev", "verified")])),
            )
            .expect(2)
            .mount(&repeated)
            .await;
        assert!(matches!(
            client(&repeated).read(&[]).await,
            Err(Failure::Unknown(message)) if message.contains("names no page after the last")
        ));
    }

    // A rate-limited list is repeated after the wait Resend names, as the SDK's retry advises.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_rate_limited_read_is_repeated() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/domains"))
            .respond_with(
                ResponseTemplate::new(429)
                    .insert_header("ratelimit-reset", "0")
                    .set_body_string("slow down"),
            )
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/domains"))
            .respond_with(ResponseTemplate::new(200).set_body_json(page(false, &[])))
            .expect(1)
            .mount(&server)
            .await;
        let listing = client(&server).read(&[]).await.expect("a read");
        assert!(listing.listed.is_empty());
    }

    // A create names the domain and its region, then asks for verification once and returns.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_create_sends_name_and_region_then_asks_to_verify() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/domains"))
            .and(body_partial_json(
                json!({ "name": "012.dev", "region": "ap-northeast-1" }),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(created("d-1", "012.dev")))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/domains/d-1/verify"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "object": "domain", "id": "d-1" })),
            )
            .expect(1)
            .mount(&server)
            .await;
        let fields = Fields::from([(String::from("region"), json!("ap-northeast-1"))]);
        let created = client(&server)
            .create(&Kind::Domain, &fields)
            .await
            .expect("created");
        assert_eq!(created.id, "d-1");
        assert_eq!(
            serde_json::to_value(&created.fields).expect("json"),
            json!({ "region": "ap-northeast-1", "status": "not_started" })
        );
    }

    // A verification Resend declines leaves the create done: the plan then holds an update.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_declined_verification_leaves_the_create_done() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/domains"))
            .respond_with(ResponseTemplate::new(200).set_body_json(created("d-1", "012.dev")))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/domains/d-1/verify"))
            .respond_with(ResponseTemplate::new(409).set_body_json(json!({
                "statusCode": 409, "name": "resource_locked", "message": "locked",
            })))
            .expect(1)
            .mount(&server)
            .await;
        let fields = Fields::from([(String::from("region"), json!("ap-northeast-1"))]);
        let created = client(&server)
            .create(&Kind::Domain, &fields)
            .await
            .expect("created");
        assert_eq!(created.id, "d-1");
        assert_eq!(
            serde_json::to_value(&created.fields).expect("json"),
            json!({ "region": "ap-northeast-1", "status": "not_started" })
        );
    }

    // A rate-limited verification is repeated after the wait Resend names.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_rate_limited_verification_is_repeated() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/domains/d-1/verify"))
            .respond_with(
                ResponseTemplate::new(429)
                    .insert_header("ratelimit-reset", "0")
                    .set_body_string("slow down"),
            )
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/domains/d-1/verify"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "object": "domain", "id": "d-1" })),
            )
            .expect(1)
            .mount(&server)
            .await;
        let fields = Fields::from([(String::from("status"), json!("verified"))]);
        assert_eq!(
            client(&server)
                .update(&Kind::Domain, &at("d-1"), &fields)
                .await,
            Ok(at("d-1"))
        );
    }

    // A 429 that names a quota is no rate limit a wait ends: it is asked once, and read as
    // limited.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_quota_is_asked_once_and_limited() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/domains"))
            .respond_with(ResponseTemplate::new(429).set_body_json(json!({
                "statusCode": 429, "name": "monthly_quota_exceeded",
                "message": "You have reached your monthly quota.",
            })))
            .expect(1)
            .mount(&server)
            .await;
        let fields = Fields::from([(String::from("region"), json!("us-east-1"))]);
        assert_eq!(
            client(&server).create(&Kind::Domain, &fields).await,
            Err(Failure::Limited {
                after: None,
                message: String::from("429: You have reached your monthly quota."),
            })
        );
    }

    // A client error is a refusal with Resend's message, a domain Resend does not hold is absent,
    // and a server error is unknown.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_domain_is_deleted_and_errors_are_classified() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/domains/d-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "object": "domain", "id": "d-1", "deleted": true,
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/domains/d-2"))
            .respond_with(ResponseTemplate::new(500).set_body_json(json!({
                "statusCode": 500, "name": "application_error", "message": "down",
            })))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/domains/d-3"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({
                "statusCode": 404, "name": "not_found", "message": "Domain not found",
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/domains"))
            .respond_with(ResponseTemplate::new(403).set_body_json(json!({
                "statusCode": 403, "name": "validation_error",
                "message": "The 012.dev domain has been registered already.",
            })))
            .mount(&server)
            .await;
        let client = client(&server);
        let kind = Kind::Domain;
        assert_eq!(client.delete(&kind, "d-1").await, Ok(()));
        assert_eq!(
            client.delete(&kind, "d-2").await,
            Err(Failure::Unknown(String::from("500: down")))
        );
        assert_eq!(
            client.delete(&kind, "d-3").await,
            Err(Failure::Absent(String::from("404: Domain not found")))
        );
        let fields = Fields::from([(String::from("region"), json!("us-east-1"))]);
        assert_eq!(
            client.create(&kind, &fields).await,
            Err(Failure::Refused(String::from(
                "403: The 012.dev domain has been registered already."
            )))
        );
        let mars = Fields::from([(String::from("region"), json!("mars-1"))]);
        assert!(matches!(
            client.create(&kind, &mars).await,
            Err(Failure::Refused(_))
        ));
    }
}
