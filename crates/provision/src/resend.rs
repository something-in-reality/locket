//! `resend`: a sending domain, verified.
//!
//! An account is a sending domain, `providers/resend/<domain>/`, whose `default.toml` holds the
//! domain's fields. The provider's token, `providers/resend/token.secret`, is an API key with
//! full access. A domain's region is fixed at its creation, so a change of it replaces the domain. A
//! domain is held to `verified`: verification runs asynchronously at Resend, so a create asks
//! for it once and returns, and an update of `status` asks again; neither waits for the result.
//! Each listed domain carries the DNS records Resend names for it as the `records` field, with
//! names relative to the domain and TXT values unquoted; the zone declares the records itself.
//! Resend holds no free field for the cluster's id on a domain.
//!
//! Create, verify and delete go through the `resend-rs` client, which retries a rate-limited
//! call as the SDK advises. Reads go through belmont's own `reqwest` client: the SDK's `Domain`
//! omits `tracking_subdomain`, and its closed `DomainStatus` and record types reject a status
//! or record kind it does not list, which would fail the read of every domain of the account.
//!
//! ```toml
//! # providers/resend/012.dev/default.toml
//! region = "ap-northeast-1"
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use reqwest::Method;
use resend_rs::rate_limit::{RetryOptions, send_with_retry_opts};
use resend_rs::types::{CreateDomainOptions, Region as Wire, VerifyDomainOptions};
use resend_rs::{Config, Error, Resend};
use secrecy::{ExposeSecret as _, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::http::{self, Call, Failure};
use crate::kind::{Effects, Info, Step};
use crate::plan::{Fields, Listed};
use crate::provider::{Context, Done, Provider};
use crate::record::Kind as ResourceKind;

/// Resend's API.
const API: &str = "https://api.resend.com/";

/// The field a domain holds its region in.
const REGION: &str = "region";

/// The field a domain holds its verification in.
const STATUS: &str = "status";

/// The field a domain holds its DNS records in.
const RECORDS: &str = "records";

/// The field a domain holds its tracking subdomain in, when it has one.
const TRACKING_SUBDOMAIN: &str = "tracking_subdomain";

/// The field a domain holds its sending and receiving capabilities in.
const CAPABILITIES: &str = "capabilities";

/// The status of a verified domain.
const VERIFIED: &str = "verified";

/// A Resend resource, by its name.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, strum::IntoStaticStr,
)]
#[strum(serialize_all = "snake_case")]
pub enum Kind {
    /// A sending domain.
    Domain {
        /// The domain's name.
        name: String,
    },
}

impl Kind {
    /// Returns whether `held`, the value of a field Resend holds, agrees with `declared`: they
    /// are equal.
    pub(crate) fn agrees(&self, _: &str, held: Option<&Json>, declared: &Json) -> bool {
        held == Some(declared)
    }

    /// Returns what the plan and the pass know of the kind: a domain's region needs a new domain,
    /// and its update asks Resend to verify it.
    pub(crate) fn info(&self) -> &'static Info {
        const DOMAIN: Info = Info {
            replaced_by: &[REGION],
            effects: Effects {
                update: Some("asks Resend to verify it"),
                ..Effects::PLAIN
            },
            ..Info::new(Step::Domain)
        };
        match self {
            Kind::Domain { .. } => &DOMAIN,
        }
    }
}

impl fmt::Display for Kind {
    /// Writes `domain/<name>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Kind::Domain { name } => write!(f, "domain/{name}"),
        }
    }
}

/// A sending domain, as its directory declares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Account {
    /// The domain, by name.
    pub(crate) domains: BTreeMap<String, Domain>,
}

/// `<domain>/default.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Domain {
    /// Where Resend sends the domain's mail from.
    region: Region,
}

/// A region Resend sends from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::Display)]
pub(crate) enum Region {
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

impl Account {
    /// Returns the domain `name` declared by `domain`.
    pub(crate) fn new(name: &str, domain: Domain) -> Account {
        Account {
            domains: BTreeMap::from([(name.to_owned(), domain)]),
        }
    }

    /// Returns the resources the account declares, each with its declared fields: its region,
    /// and that it is verified.
    pub(crate) fn resources(&self) -> Vec<(Kind, Fields<Json>)> {
        self.domains
            .iter()
            .map(|(name, domain)| {
                let fields = Fields::from([
                    (String::from(REGION), Json::from(domain.region.to_string())),
                    (String::from(STATUS), Json::from(VERIFIED)),
                ]);
                (Kind::Domain { name: name.clone() }, fields)
            })
            .collect()
    }
}

/// The list of domains, as Resend answers it: each domain's id and name.
#[derive(Debug, Deserialize)]
struct Listing {
    data: Vec<Summary>,
}

/// A domain in the list.
#[derive(Debug, Deserialize)]
struct Summary {
    id: String,
    name: String,
}

/// A domain, as Resend describes it by its id.
#[derive(Debug, Deserialize)]
struct Described {
    id: String,
    name: String,
    status: String,
    region: String,
    #[serde(default)]
    records: Vec<Record>,
    tracking_subdomain: Option<String>,
    capabilities: Option<Json>,
}

/// One DNS record Resend names for a domain.
#[derive(Debug, Serialize, Deserialize)]
struct Record {
    record: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    value: String,
    ttl: Option<String>,
    #[serde(default)]
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    priority: Option<i32>,
}

/// Returns `name` relative to `domain`: `@` for the domain itself, and the label before it for a
/// name Resend writes in full.
fn relative(name: &str, domain: &str) -> String {
    match name.strip_suffix(domain) {
        Some("") => String::from("@"),
        Some(label) if label.ends_with('.') => label.trim_end_matches('.').to_owned(),
        _ if name.is_empty() => String::from("@"),
        _ => name.to_owned(),
    }
}

/// Returns `value` without the quotes Resend puts around some TXT values.
fn unquoted(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .unwrap_or(value)
}

impl Record {
    /// Returns the record as the plan shows it, named relative to `domain`.
    fn normalised(self, domain: &str) -> Record {
        Record {
            name: relative(&self.name, domain),
            value: unquoted(&self.value).to_owned(),
            ..self
        }
    }
}

impl Described {
    /// Returns the domain as the plan holds it: its region and status, its records, and its
    /// tracking subdomain and capabilities where Resend states them.
    fn listed(self) -> Listed {
        let records = self
            .records
            .into_iter()
            .map(|record| record.normalised(&self.name))
            .map(|record| serde_json::to_value(record).unwrap_or_default())
            .collect::<Vec<_>>();
        let mut fields = Fields::from([
            (String::from(REGION), Json::from(self.region)),
            (String::from(STATUS), Json::from(self.status)),
            (String::from(RECORDS), Json::from(records)),
        ]);
        let stated = [
            (TRACKING_SUBDOMAIN, self.tracking_subdomain.map(Json::from)),
            (CAPABILITIES, self.capabilities),
        ];
        fields.extend(
            stated
                .into_iter()
                .filter_map(|(field, value)| Some((String::from(field), value?))),
        );
        Listed {
            kind: ResourceKind::Resend(Kind::Domain { name: self.name }),
            id: self.id,
            fields,
            marked: false,
        }
    }
}

/// One account's client: its token, belmont's `reqwest` client for reads, and the SDK's over the
/// same client for writes.
#[derive(Clone)]
pub(crate) struct Client {
    http: reqwest::Client,
    token: SecretString,
    domains: BTreeSet<String>,
    api: String,
    sdk: Resend,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("resend::Client").finish_non_exhaustive()
    }
}

/// Returns the message of a Resend error body.
fn message(body: &[u8]) -> Option<String> {
    let body: Json = serde_json::from_slice(body).ok()?;
    body["message"].as_str().map(str::to_owned)
}

/// Returns the failure of a non-success `status` with `message`: a refusal for a client error,
/// unknown for a server error.
fn declined(status: u16, message: &str) -> Failure {
    let text = format!("{status}: {message}");
    if status >= 500 {
        Failure::Unknown(text)
    } else {
        Failure::Refused(text)
    }
}

/// Returns the failure an SDK error stands for.
fn failure(error: Error) -> Failure {
    match error {
        Error::Http(error) => Failure::sent(error),
        Error::Resend { status, error } => declined(status, &error.message),
        Error::Parse {
            status: Some(status),
            ..
        } => declined(status, "no message"),
        Error::RateLimit { .. } => declined(429, "the rate limit holds"),
        other => Failure::Unknown(other.to_string()),
    }
}

/// Runs the SDK call `call`, repeated while Resend rate-limits it, as the SDK's retry advises.
async fn retried<T, A>(call: impl Fn() -> A + Send) -> Call<T>
where
    T: Send,
    A: Future<Output = resend_rs::Result<T>> + Send,
{
    send_with_retry_opts(call, &RetryOptions::default())
        .await
        .map_err(failure)
}

impl Client {
    /// Returns the client of `account` with `token`.
    pub(crate) fn new(account: &Account, token: SecretString) -> Client {
        Client::at(account, token, API)
    }

    /// Returns the client of `account` against the API at `api`.
    pub(crate) fn at(account: &Account, token: SecretString, api: &str) -> Client {
        let http = http::client();
        let api = format!("{}/", api.trim_end_matches('/'));
        let base = reqwest::Url::parse(&api).expect("the API's address is a URL");
        let config = Config::builder(token.expose_secret())
            .base_url(base)
            .client(http.clone())
            .build();
        Client {
            http,
            token,
            domains: account.domains.keys().cloned().collect(),
            api,
            sdk: Resend::with_config(config),
        }
    }

    /// Sends `method` to `path` with `body`, and reads the answer as `T`.
    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&Json>,
    ) -> Call<T> {
        let mut authorization = reqwest::header::HeaderValue::try_from(format!(
            "Bearer {}",
            self.token.expose_secret()
        ))
        .map_err(|_| Failure::Refused(String::from("the token is no header value")))?;
        authorization.set_sensitive(true);
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.api))
            .header(reqwest::header::AUTHORIZATION, authorization);
        if let Some(body) = body {
            request = request.json(body);
        }
        http::read(request.send().await, message).await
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

    /// Lists the domains the account declares and `owned`, each described by its id for its
    /// records. Resend answers a list without `limit` whole.
    async fn read(&self, owned: &[&Kind]) -> Call<Vec<Listed>> {
        let listing: Listing = self.call(Method::GET, "domains", None).await?;
        let named = |name: &str| {
            self.domains.contains(name)
                || owned
                    .iter()
                    .any(|kind| matches!(kind, Kind::Domain { name: owned } if owned == name))
        };
        let mut domains = Vec::with_capacity(listing.data.len());
        for Summary { id, .. } in listing
            .data
            .into_iter()
            .filter(|summary| named(&summary.name))
        {
            let domain: Described = self
                .call(Method::GET, &format!("domains/{id}"), None)
                .await?;
            domains.push(domain.listed());
        }
        Ok(domains)
    }

    /// Creates the domain `kind` in its declared region, asks Resend to verify it, and returns
    /// its id. Resend verifies after the domain's records stand: a verification the request
    /// does not reach is asked again by the update the plan then holds.
    async fn create(&self, _: &mut Context<'_>, kind: &Kind, fields: &Fields<Json>) -> Call<Done> {
        let Kind::Domain { name } = kind;
        let region: Wire = serde_json::from_value(fields.get(REGION).cloned().unwrap_or_default())
            .map_err(|_| Failure::Refused(format!("{name}: the region is not Resend's")))?;
        let created = retried(|| {
            self.sdk
                .domains
                .create(CreateDomainOptions::new(name).with_region(region.clone()))
        })
        .await?;
        let id: &str = created.id.as_ref();
        let _verification =
            retried(|| self.sdk.domains.verify(id, VerifyDomainOptions::new())).await;
        Ok(id.to_owned().into())
    }

    /// Asks Resend to verify the domain held as `id`, the one field an update sets, and returns
    /// its id.
    async fn update(
        &self,
        _: &mut Context<'_>,
        _: &Kind,
        id: &str,
        fields: &Fields<Json>,
    ) -> Call<Done> {
        if fields.keys().any(|field| field != STATUS) {
            return Err(Failure::Refused(String::from(
                "Resend changes no field of a domain but its verification",
            )));
        }
        retried(|| self.sdk.domains.verify(id, VerifyDomainOptions::new()))
            .await
            .map(|_| id.to_owned().into())
    }

    /// Writes nothing and returns `id`: A domain holds no field for the cluster's id.
    async fn mark(&self, _: &mut Context<'_>, _: &Kind, id: &str) -> Call<Done> {
        Ok(id.to_owned().into())
    }

    /// Deletes the domain held as `id`.
    async fn delete(&self, _: &mut Context<'_>, _: &Kind, id: &str) -> Call<Done> {
        retried(|| self.sdk.domains.delete(id))
            .await
            .map(|_| id.to_owned().into())
    }
}

#[cfg(test)]
mod tests {
    use secrecy::SecretString;
    use serde_json::{Value as Json, json};
    use wiremock::matchers::{body_partial_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{Account, Client, Domain, Kind, Record, relative, unquoted};
    use crate::http::Failure;
    use crate::plan::Fields;
    use crate::provider::Provider as _;
    use crate::provider::testing::context;

    const TOKEN: &str = "re_test";

    fn client(server: &MockServer) -> Client {
        let domain = toml::from_str("region = \"eu-west-1\"").expect("a domain");
        Client::at(
            &Account::new("012.dev", domain),
            SecretString::from(TOKEN),
            &server.uri(),
        )
    }

    fn domain(name: &str) -> Kind {
        Kind::Domain {
            name: name.to_owned(),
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

    #[test]
    fn a_domain_is_held_to_its_region_and_verified() {
        let domain = toml::from_str("region = \"ap-northeast-1\"").expect("a domain");
        let account = Account::new("012.dev", domain);
        let lines: Vec<String> = account
            .resources()
            .iter()
            .map(|(kind, fields)| {
                format!("{kind} {}", serde_json::to_string(fields).expect("json"))
            })
            .collect();
        assert_eq!(
            lines,
            [r#"domain/012.dev {"region":"ap-northeast-1","status":"verified"}"#]
        );
        assert!(toml::from_str::<Domain>("region = \"mars-1\"").is_err());
        assert!(toml::from_str::<Domain>("[keys.server]\ndomain = \"012.dev\"").is_err());
    }

    #[test]
    fn only_the_region_replaces_a_domain() {
        assert!(domain("012.dev").info().replaces("region"));
        assert!(!domain("012.dev").info().replaces("status"));
    }

    #[test]
    fn names_are_relative_and_txt_values_unquoted() {
        assert_eq!(relative("links.012.dev", "012.dev"), "links");
        assert_eq!(relative("012.dev", "012.dev"), "@");
        assert_eq!(relative("", "012.dev"), "@");
        assert_eq!(relative("send", "012.dev"), "send");
        assert_eq!(relative("x012.dev", "012.dev"), "x012.dev");
        assert_eq!(
            unquoted("\"v=spf1 include:amazonses.com ~all\""),
            "v=spf1 include:amazonses.com ~all"
        );
        assert_eq!(unquoted("p=MIG"), "p=MIG");
        let record: Record = serde_json::from_value(json!({
            "record": "Tracking", "type": "CNAME", "name": "links.012.dev",
            "value": "links1.resend-dns.com", "ttl": "Auto", "status": "verified",
        }))
        .expect("a record");
        assert_eq!(record.normalised("012.dev").name, "links");
    }

    // The list names the domains and each of the account's is described by its id, with its
    // records normalised; a status and a record kind the SDK does not list are held as Resend
    // states them; another account's domain is not read.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_domain_is_read_by_listing_and_by_id() {
        let server = MockServer::start().await;
        let bearer = format!("Bearer {TOKEN}");
        Mock::given(method("GET"))
            .and(path("/domains"))
            .and(header("authorization", bearer.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "object": "list", "has_more": false,
                "data": [
                    { "id": "d-1", "name": "012.dev", "status": "temporary_failure" },
                    { "id": "d-9", "name": "other.dev", "status": "verified" },
                ],
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/domains/d-1"))
            .and(header("authorization", bearer.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "object": "domain", "id": "d-1", "name": "012.dev",
                "status": "temporary_failure", "region": "eu-west-1",
                "tracking_subdomain": "links",
                "capabilities": { "sending": "enabled", "receiving": "disabled" },
                "records": [
                    { "record": "SPF", "name": "send", "type": "TXT", "ttl": "Auto",
                      "status": "verified", "value": "\"v=spf1 include:amazonses.com ~all\"" },
                    { "record": "SPF", "name": "send", "type": "MX", "ttl": "Auto",
                      "status": "verified", "priority": 10,
                      "value": "feedback-smtp.eu-west-1.amazonses.com" },
                    { "record": "Tracking", "name": "links.012.dev", "type": "CNAME",
                      "ttl": "Auto", "status": "pending", "value": "links1.resend-dns.com" },
                    { "record": "TrackingCAA", "name": "", "type": "CAA", "ttl": "Auto",
                      "status": "pending", "value": "0 issue \"amazon.com\"" },
                ],
            })))
            .expect(1)
            .mount(&server)
            .await;

        let listed = client(&server).read(&[]).await.expect("a read");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "d-1");
        assert_eq!(
            listed[0].kind,
            crate::Kind::Resend(Kind::Domain {
                name: "012.dev".into()
            })
        );
        assert!(!listed[0].marked);
        assert_eq!(
            serde_json::to_value(&listed[0].fields).expect("json"),
            json!({
                "region": "eu-west-1",
                "status": "temporary_failure",
                "tracking_subdomain": "links",
                "capabilities": { "sending": "enabled", "receiving": "disabled" },
                "records": [
                    { "record": "SPF", "type": "TXT", "name": "send", "ttl": "Auto",
                      "status": "verified", "value": "v=spf1 include:amazonses.com ~all" },
                    { "record": "SPF", "type": "MX", "name": "send", "ttl": "Auto",
                      "status": "verified", "priority": 10,
                      "value": "feedback-smtp.eu-west-1.amazonses.com" },
                    { "record": "Tracking", "type": "CNAME", "name": "links", "ttl": "Auto",
                      "status": "pending", "value": "links1.resend-dns.com" },
                    { "record": "TrackingCAA", "type": "CAA", "name": "@", "ttl": "Auto",
                      "status": "pending", "value": "0 issue \"amazon.com\"" },
                ],
            })
        );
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
        assert_eq!(
            client(&server)
                .create(&mut context(), &domain("012.dev"), &fields)
                .await
                .map(|done| done.id),
            Ok(String::from("d-1"))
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
        assert_eq!(
            client(&server)
                .create(&mut context(), &domain("012.dev"), &fields)
                .await
                .map(|done| done.id),
            Ok(String::from("d-1"))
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
                .update(&mut context(), &domain("012.dev"), "d-1", &fields)
                .await
                .map(|done| done.id),
            Ok(String::from("d-1"))
        );
    }

    // An update sets nothing but the verification.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_update_of_another_field_is_refused_unsent() {
        let server = MockServer::start().await;
        let fields = Fields::from([(String::from("region"), json!("us-east-1"))]);
        let refused = client(&server)
            .update(&mut context(), &domain("012.dev"), "d-1", &fields)
            .await
            .map(|done| done.id);
        assert!(matches!(refused, Err(Failure::Refused(_))));
        assert!(
            server
                .received_requests()
                .await
                .expect("requests")
                .is_empty()
        );
    }

    // A client error is a refusal with Resend's message; a server error is unknown.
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
        Mock::given(method("POST"))
            .and(path("/domains"))
            .respond_with(ResponseTemplate::new(403).set_body_json(json!({
                "statusCode": 403, "name": "validation_error",
                "message": "The 012.dev domain has been registered already.",
            })))
            .mount(&server)
            .await;
        let client = client(&server);
        let kind = domain("012.dev");
        assert_eq!(
            client
                .delete(&mut context(), &kind, "d-1")
                .await
                .map(|done| done.id),
            Ok(String::from("d-1"))
        );
        assert_eq!(
            client
                .delete(&mut context(), &kind, "d-2")
                .await
                .map(|done| done.id),
            Err(Failure::Unknown(String::from("500: down")))
        );
        let fields = Fields::from([(String::from("region"), json!("us-east-1"))]);
        assert_eq!(
            client
                .create(&mut context(), &kind, &fields)
                .await
                .map(|done| done.id),
            Err(Failure::Refused(String::from(
                "403: The 012.dev domain has been registered already."
            )))
        );
        let mars = Fields::from([(String::from("region"), json!("mars-1"))]);
        assert!(matches!(
            client
                .create(&mut context(), &kind, &mars)
                .await
                .map(|done| done.id),
            Err(Failure::Refused(_))
        ));
    }
}
