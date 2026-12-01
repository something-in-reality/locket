//! `resend`: a sending domain, verified.
//!
//! An account is a sending domain, `services/resend/<domain>/`, whose `default.toml` holds the
//! domain's fields. The provider's token, `services/resend/token.secret`, is an API key with
//! full access. A domain's region is fixed at its creation, so a change of it replaces the domain. A
//! domain is held to `verified`, which `partially_verified` and `partially_failed` also meet:
//! Resend holds a domain it sends from in either while one of its sending records, or one of its
//! features, is not verified. Verification runs asynchronously at Resend, so a create asks
//! for it once and returns, and an update of `status` asks again; neither waits for the result.
//!
//! Every call goes through the `resend-rs` client, which retries a rate-limited call as the SDK
//! advises. The list of domains is read through the SDK's `send_raw` as JSON, holding a domain's
//! status and region as Resend states them: the SDK's `Domain` has a closed `DomainStatus`, which
//! lacks Resend's `temporary_failure`, so its typed list fails the read of every domain of the
//! account while one domain is in that status.
//!
//! ```toml
//! # services/resend/012.dev/default.toml
//! region = "ap-northeast-1"
//! ```

use std::fmt;
use std::time::Duration;

use resend_rs::rate_limit::{RetryOptions, send_with_retry_opts};
use resend_rs::types::{CreateDomainOptions, Region as Wire, VerifyDomainOptions};
use resend_rs::{Config, Error, Resend};
use secrecy::{ExposeSecret as _, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::http::{self, Call, Failure};
use crate::kind::{self, Effects, Info, Step};
use crate::plan::{Fields, Listed, Listing};
use crate::provider::Provider;
use crate::resource::Kind as ResourceKind;

/// Resend's API.
const API: &str = "https://api.resend.com/";

/// The field a domain holds its region in.
const REGION: &str = "region";

/// The field a domain holds its verification in.
const STATUS: &str = "status";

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
    /// and its update asks Resend to verify it, which Resend does after the call returns.
    fn info(&self) -> &'static Info {
        const DOMAIN: Info = Info {
            replaced_by: &[REGION],
            asynchronous: &[STATUS],
            effects: Effects {
                update: Some("asks Resend to verify it"),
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

impl Domain {
    /// Returns the resource the domain declares, with its declared fields: its region,
    /// and that it is verified.
    pub(crate) fn resources(&self) -> Vec<(Kind, Fields<Json>)> {
        let fields = Fields::from([
            (String::from(REGION), Json::from(self.region.to_string())),
            (String::from(STATUS), Json::from(VERIFIED)),
        ]);
        vec![(Kind::Domain, fields)]
    }
}

/// The list of domains, as Resend answers it.
#[derive(Debug, Deserialize)]
struct Domains {
    data: Vec<Summary>,
}

/// A domain in the list: its id, name, status and region.
#[derive(Debug, Deserialize)]
struct Summary {
    id: String,
    name: String,
    status: String,
    region: String,
}

impl Summary {
    /// Returns the domain as the plan holds it: its region and status.
    fn listed(self) -> Listed {
        Listed {
            kind: ResourceKind::Resend(Kind::Domain),
            id: self.id,
            fields: Fields::from([
                (String::from(REGION), Json::from(self.region)),
                (String::from(STATUS), Json::from(self.status)),
            ]),
        }
    }
}

/// One account's client: its domain and the SDK over belmont's `reqwest` client.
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
    match error {
        Error::Http(error) => Failure::sent(error),
        Error::Resend { status, error } => declined(status, &error.message),
        Error::Parse {
            status: Some(status),
            ..
        } => declined(status, "no message"),
        Error::RateLimit {
            ratelimit_reset, ..
        } => Failure::Limited {
            after: ratelimit_reset.map(Duration::from_secs),
            message: String::from("429: the rate limit holds"),
        },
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
}

impl Provider for Client {
    type Kind = Kind;

    fn kind(kind: &ResourceKind) -> Option<&Kind> {
        match kind {
            ResourceKind::Resend(kind) => Some(kind),
            _ => None,
        }
    }

    /// Lists the account's domain. Resend answers a list without `limit` whole.
    async fn read(&self, _: &[&Kind]) -> Call<Listing> {
        let listing = retried(|| {
            self.sdk.send_raw(
                reqwest::Method::GET,
                "/domains",
                None::<()>,
                None::<()>,
                None,
            )
        })
        .await?;
        let (Domains { data }, unseen) = http::parse(listing)
            .map_err(|error| Failure::Unknown(format!("reading the list of domains: {error}")))?;
        let listed = data
            .into_iter()
            .filter(|summary| summary.name == self.domain)
            .map(Summary::listed)
            .collect();
        Ok(Listing { listed, unseen })
    }

    /// Creates the domain `kind` in its declared region, asks Resend to verify it, and returns
    /// the domain Resend answers the create with. Resend verifies after the domain's records
    /// stand: a verification the request does not reach is asked again by the update the plan
    /// then holds.
    async fn create(&self, kind: &Kind, fields: &Fields<Json>) -> Call<Listed> {
        let Kind::Domain = kind;
        let name = &self.domain;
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

    /// Asks Resend to verify the domain held as `held`, the one field an update sets, and returns
    /// it as held: Resend verifies after the call returns.
    async fn update(&self, _: &Kind, held: &Listed, fields: &Fields<Json>) -> Call<Listed> {
        if fields.keys().any(|field| field != STATUS) {
            return Err(Failure::Refused(String::from(
                "Resend changes no field of a domain but its verification",
            )));
        }
        retried(|| {
            self.sdk
                .domains
                .verify(&held.id, VerifyDomainOptions::new())
        })
        .await?;
        Ok(held.clone())
    }

    /// Deletes the domain held as `id`.
    async fn delete(&self, _: &Kind, id: &str) -> Call<()> {
        retried(|| self.sdk.domains.delete(id)).await.map(drop)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::kind::Kind as _;
    use secrecy::SecretString;
    use serde_json::{Value as Json, json};
    use wiremock::matchers::{body_partial_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{Client, Domain, Kind};
    use crate::http::Failure;
    use crate::plan::{Fields, Held, Listed, Listing, Plan};
    use crate::provider::Provider as _;
    use crate::resource::{Provider, Resource};

    const TOKEN: &str = "re_test";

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

    /// Returns the word of the plan of the declared domain `012.dev` in `eu-west-1`, against
    /// Resend holding it in `eu-west-1` with `status`.
    fn word(status: &str) -> &'static str {
        let domain: Domain = toml::from_str("region = \"eu-west-1\"").expect("a domain");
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

    #[test]
    fn a_domain_is_held_to_its_region_and_verified() {
        let domain: Domain = toml::from_str("region = \"ap-northeast-1\"").expect("a domain");
        let lines: Vec<String> = domain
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
        assert!(toml::from_str::<Domain>("region = \"mars-1\"").is_err());
        assert!(toml::from_str::<Domain>("[keys.server]\ndomain = \"012.dev\"").is_err());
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
        let agrees =
            |status: &str| Kind::Domain.agrees("status", Some(&json!(status)), &verified);
        for status in ["verified", "partially_verified", "partially_failed"] {
            assert!(agrees(status), "{status}");
        }
        for status in ["not_started", "pending", "failed", "temporary_failure", "unheard_of"] {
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
        for status in ["not_started", "pending", "failed", "temporary_failure", "unheard_of"] {
            assert_eq!(word(status), "changes", "{status}");
        }
    }

    // One list of the domains holds the account's region and status as Resend states them,
    // including a status the SDK's `DomainStatus` lacks; another account's domain is not read.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_domain_is_read_from_the_list() {
        let server = MockServer::start().await;
        let bearer = format!("Bearer {TOKEN}");
        Mock::given(method("GET"))
            .and(path("/domains"))
            .and(header("authorization", bearer.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "object": "list", "has_more": false,
                "data": [
                    { "id": "d-1", "name": "012.dev", "status": "temporary_failure",
                      "region": "eu-west-1", "created_at": "2026-01-01 00:00:00.000000+00",
                      "capabilities": { "sending": "enabled", "receiving": "disabled" } },
                    { "id": "d-9", "name": "other.dev", "status": "verified",
                      "region": "us-east-1", "created_at": "2026-01-01 00:00:00.000000+00" },
                ],
            })))
            .expect(1)
            .mount(&server)
            .await;

        let listed = client(&server).read(&[]).await.expect("a read").listed;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "d-1");
        assert_eq!(listed[0].kind, crate::Kind::Resend(Kind::Domain));
        assert_eq!(
            serde_json::to_value(&listed[0].fields).expect("json"),
            json!({ "region": "eu-west-1", "status": "temporary_failure" })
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

    // An update sets nothing but the verification.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_update_of_another_field_is_refused_unsent() {
        let server = MockServer::start().await;
        let fields = Fields::from([(String::from("region"), json!("us-east-1"))]);
        let refused = client(&server)
            .update(&Kind::Domain, &at("d-1"), &fields)
            .await;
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
        let kind = Kind::Domain;
        assert_eq!(client.delete(&kind, "d-1").await, Ok(()));
        assert_eq!(
            client.delete(&kind, "d-2").await,
            Err(Failure::Unknown(String::from("500: down")))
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
