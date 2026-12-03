//! Resend as an [`engine::Provider`](crate::engine::Provider): an account is a Resend team,
//! `accounts/resend/<team>.toml`, which lists the team's sending domains, each with the region
//! Resend sends its mail from; the provider's token, `accounts/resend/token.secret`, is an API
//! key with full access.
//!
//! ```toml
//! # accounts/resend/acme.toml
//! [domains."012.dev"]
//! region = "ap-northeast-1"
//! ```
//!
//! A domain the team holds and the file does not list is deleted. A domain's region is fixed at
//! its creation, so a change of it replaces the domain. A domain is held verified, which Resend's
//! `partially_verified` and `partially_failed` also meet, and `pending`, a verification Resend
//! runs: a create asks Resend to verify the domain, and an update asks again; neither waits for
//! the result. The records Resend requires of a domain are its state's, read from Resend, which
//! the zone that holds the domain then holds
//! ([`cloudflare`](crate::cloudflare::kinds::record)).
//!
//! A read lists the team's domains as Resend pages them, `limit` domains `after` the last of the
//! page before, while a page says more remain, then reads each declared domain singly, which
//! holds its records. The reads go through the SDK's `send_raw` as JSON, holding a domain's
//! status and region as Resend states them: the SDK's `Domain` has a closed `DomainStatus`, which
//! lacks Resend's `temporary_failure`. Every call is sent again as [`http::retry`] says: after a
//! rate limit, at the wait Resend states, and after a lost or failed answer as its method allows.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use declaration::dns;
use reqwest::Method;
use resend_rs::list_opts::ListOptions;
use resend_rs::types::{CreateDomainOptions, Region as Wire, VerifyDomainOptions};
use resend_rs::{Config, Error, Resend as Sdk};
use secrecy::{ExposeSecret as _, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::engine::{Context, Held, Kind, Kinds, Known, Listing, Provider, Refused};
use crate::http::{self, Call, Failure, Pace, Unseen};

#[cfg(test)]
mod tests;

/// Resend's API.
const API: &str = "https://api.resend.com/";

/// The domains one page of a list holds at most: Resend's maximum `limit`.
const PAGE: u8 = 100;

/// The status of a verified domain.
const VERIFIED: &str = "verified";

/// The status of a domain Resend is verifying.
const PENDING: &str = "pending";

/// The statuses a domain is held in: [`VERIFIED`]; `partially_verified` and `partially_failed`,
/// in which one of two sending records, or one of sending and receiving, is not verified; and
/// [`PENDING`].
const HELD: [&str; 4] = [VERIFIED, "partially_verified", "partially_failed", PENDING];

/// The records Resend requires of a new domain, by type and name relative to the domain, as its
/// documentation states them: its DKIM key, and the MX and SPF records of its `send` subdomain.
pub const REQUIRED: [(dns::Type, &str); 3] = [
    (dns::Type::Txt, "resend._domainkey"),
    (dns::Type::Mx, "send"),
    (dns::Type::Txt, "send"),
];

/// Resend: a team's sending domains.
#[derive(Debug, Clone, Copy)]
pub struct Resend;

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

/// A team's file, `accounts/resend/<team>.toml`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct File {
    /// The team's sending domains.
    #[serde(default)]
    pub domains: BTreeMap<dns::Domain, Sending>,
}

/// A sending domain as a team's file states it.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sending {
    /// Where Resend sends the domain's mail from.
    pub region: Region,
}

impl Provider for Resend {
    const NAME: &'static str = "resend";
    type Account = File;
    type Client<'a> = Client;

    fn kinds() -> Kinds<Resend> {
        Kinds::new().with::<Domain>()
    }
}

/// A sending domain of a team.
#[derive(Debug, Clone, Copy)]
pub struct Domain;

/// A sending domain's fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DomainState {
    /// Where Resend sends the domain's mail from, as Resend names it.
    pub region: String,
    /// Its verification.
    pub status: String,
    /// The records Resend requires of it, as Resend lists them.
    pub records: Vec<Record>,
}

impl Kind for Domain {
    type Provider = Resend;
    type Key = dns::Domain;
    type State = DomainState;

    const NAME: &'static str = "domain";

    /// Each domain of the file, in its region; its status and records are those held where its
    /// status is one of [`HELD`].
    fn desired(
        cx: &Context<'_, Resend>,
    ) -> Result<Vec<(dns::Domain, Known<DomainState>)>, Refused> {
        Ok(cx
            .file
            .domains
            .iter()
            .map(|(name, sending)| {
                let held = cx.observed.get::<Domain>(cx.account, name);
                let records = held.map(|held| held.state.records.clone());
                let status = held
                    .map(|held| held.state.status.as_str())
                    .filter(|status| HELD.contains(status))
                    .unwrap_or(VERIFIED);
                let state = DomainState {
                    region: sending.region.to_string(),
                    status: status.to_owned(),
                    records: records.unwrap_or_default(),
                };
                (name.clone(), Known::Now(state))
            })
            .collect())
    }

    fn replaces(held: &DomainState, desired: &DomainState) -> bool {
        held.region != desired.region
    }

    fn effect(
        _: &dns::Domain,
        held: &DomainState,
        desired: Option<&DomainState>,
    ) -> Option<&'static str> {
        match desired {
            Some(desired) if Domain::replaces(held, desired) => Some("a new DKIM key"),
            Some(_) => Some("asks Resend to verify it"),
            None => None,
        }
    }

    /// Lists the team's domains, and reads each declared one singly, with its records.
    async fn list(
        c: &crate::engine::Client<'_, Self>,
        declared: &[(dns::Domain, Known<DomainState>)],
    ) -> Call<Listing<Domain>> {
        let (domains, mut unseen) = c.list().await?;
        let mut listing = Listing::default();
        for summary in domains {
            let Ok(name) = summary.name.parse::<dns::Domain>() else {
                listing
                    .notes
                    .push(format!("holds `{}`, no DNS name", summary.name));
                continue;
            };
            let summary = if declared.iter().any(|(key, _)| *key == name) {
                let (domain, seen) = c.get(&name, &summary.id).await?;
                unseen.extend(seen);
                domain
            } else {
                summary
            };
            listing.held.push(summary.held(name));
        }
        listing.notes.extend(http::unread(unseen));
        Ok(listing)
    }

    /// Creates the domain in its region, asks Resend to verify it, and returns the domain as
    /// Resend answers the create, `pending` once Resend took the verification. Resend verifies
    /// after the domain's records stand: a verification the request does not reach is asked
    /// again by the update the next plan holds.
    async fn create(
        c: &crate::engine::Client<'_, Self>,
        key: &dns::Domain,
        desired: &DomainState,
    ) -> Call<Held<Domain>> {
        let region: Wire =
            serde_json::from_value(Json::from(desired.region.clone())).map_err(|_| {
                Failure::Refused(format!("region `{}` is not Resend's", desired.region))
            })?;
        let name = key.as_str();
        let created = sent(&Method::POST, || {
            c.sdk
                .domains
                .create(CreateDomainOptions::new(name).with_region(region.clone()))
        })
        .await?;
        let id: &str = created.id.as_ref();
        let verification = sent(&Method::POST, || {
            c.sdk.domains.verify(id, VerifyDomainOptions::new())
        })
        .await;
        let status = match verification {
            Ok(_) => Json::from(PENDING),
            Err(_) => serde_json::to_value(created.status).unwrap_or_default(),
        };
        let records = serde_json::to_value(created.records.unwrap_or_default())
            .and_then(serde_json::from_value)
            .unwrap_or_default();
        Ok(Held {
            key: key.clone(),
            id: id.to_owned(),
            state: DomainState {
                region: desired.region.clone(),
                status: status.as_str().unwrap_or_default().to_owned(),
                records,
            },
        })
    }

    /// Asks Resend to verify the domain, and returns it `pending`: Resend verifies after the
    /// call returns.
    async fn update(
        c: &crate::engine::Client<'_, Self>,
        held: &Held<Domain>,
        _: &DomainState,
    ) -> Call<Held<Domain>> {
        sent(&Method::POST, || {
            c.sdk.domains.verify(&held.id, VerifyDomainOptions::new())
        })
        .await?;
        let mut verifying = held.clone();
        verifying.state.status = PENDING.to_owned();
        Ok(verifying)
    }

    async fn delete(c: &crate::engine::Client<'_, Self>, held: &Held<Domain>) -> Call<()> {
        sent(&Method::DELETE, || c.sdk.domains.delete(&held.id))
            .await
            .map(drop)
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
pub struct Record {
    /// The type, as `TXT`.
    pub r#type: String,
    /// The name, relative to the domain.
    pub name: String,
    /// The value.
    pub value: String,
    /// The preference of an `MX` record.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<u16>,
}

impl http::Answer for Record {
    #[rustfmt::skip]
    const IGNORED: &'static [&'static str] = &[
        "record", "ttl", "routing_policy", "proxy_status", "status",
    ];
}

impl Summary {
    /// Returns the domain as it is held, at `name`.
    fn held(self, name: dns::Domain) -> Held<Domain> {
        Held {
            key: name,
            id: self.id,
            state: DomainState {
                region: self.region,
                status: self.status,
                records: self.records.unwrap_or_default(),
            },
        }
    }
}

/// A team's client: the SDK over locket's `reqwest` client.
#[derive(Clone)]
pub struct Client {
    sdk: Sdk,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("resend::Client").finish_non_exhaustive()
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
    /// Returns the client of a team with `token`.
    #[must_use]
    pub fn new(token: &SecretString) -> Client {
        Client::at(token, API)
    }

    /// Returns the client of a team with `token`, against the API at `api`.
    #[must_use]
    pub fn at(token: &SecretString, api: &str) -> Client {
        let base = reqwest::Url::parse(api).expect("the API's address is a URL");
        let config = Config::builder(token.expose_secret())
            .base_url(base)
            .client(http::client())
            .build();
        Client {
            sdk: Sdk::with_config(config),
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

    /// Returns the domain `name` held as `id`, with its records.
    async fn get(&self, name: &dns::Domain, id: &str) -> Call<(Summary, Unseen)> {
        let path = format!("/domains/{id}");
        let answer = sent(&Method::GET, || {
            self.sdk
                .send_raw(Method::GET, &path, None::<()>, None::<()>, None)
        })
        .await?;
        http::read(answer)
            .map_err(|error| Failure::Unknown(format!("failed to read domain `{name}`: {error}")))
    }
}
