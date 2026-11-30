//! `cloudflare`: the DNS records, settings and bot management of a zone.
//!
//! An account is a zone, `providers/cloudflare/<zone>/`. Its `default.toml` holds the zone's
//! settings and bot management, and each other `<name>.toml` a group of its records; a group's
//! name is for people and is no part of a record's identity. The provider's token,
//! `providers/cloudflare/token.secret`, is an API token with Zone Read and DNS Write on every
//! zone, and Zone Settings Write and Bot Management Write on a zone that declares either. A zone
//! is found by its name; belmont creates and deletes no zone.
//!
//! ```toml
//! # providers/cloudflare/012.dev/default.toml
//! settings = { ssl = "strict", always_use_https = "on" }
//! bot-management = { fight_mode = false }
//!
//! # providers/cloudflare/012.dev/mail.toml
//! [[records]]
//! type     = "MX"
//! name     = "012.dev"
//! content  = "aspmx.l.google.com"
//! priority = 1
//! ttl      = 3600
//! ```
//!
//! A record is identified by its type, name and content, and a CNAME, the one record at its
//! name, by its type and name. A record's `comment` holds the cluster's id.
//!
//! A held record's name is read in full, lower case, without a trailing dot, and its content as
//! the declaration writes it when both are the same: a CNAME target up to case and one trailing
//! dot, a TXT up to quoting and splitting into 255-byte strings, an AAAA up to address notation.
//! A record is changed by overwriting it whole, so its comment and tags are kept; a proxied
//! record's TTL is 1. A setting is patched with its typed value and never deleted; bot
//! management is written in part, and a declared field its plan does not hold reads as declared.
//! A request is sent again, twice, on 408, 409, 429 and 5xx, after the response's `Retry-After`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::Ipv6Addr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::{AUTHORIZATION, HeaderMap, RETRY_AFTER};
use reqwest::{Method, StatusCode};
use secrecy::{ExposeSecret as _, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::Mark;
use crate::http::{self, Call, Failure};
use crate::kind::{Exists, Info, Step};
use crate::plan::{Fields, Listed};
use crate::provider::{Context, Done, Provider};
use crate::record::Kind as ResourceKind;

/// Cloudflare's API.
const API: &str = "https://api.cloudflare.com/client/v4/";

/// The field a record holds its content in.
pub(crate) const CONTENT: &str = "content";

/// The field a setting holds its value in.
const VALUE: &str = "value";

/// How many objects one page of a list holds.
const PER_PAGE: u32 = 100;

/// How many times a request is sent again after its first attempt.
const RETRIES: u32 = 2;

/// The longest a retry waits when the response names no `Retry-After`.
const BACKOFF_CEILING: Duration = Duration::from_secs(8);

/// The longest `Retry-After` a retry honours.
const RETRY_AFTER_CEILING: Duration = Duration::from_secs(60);

/// A Cloudflare resource, with the name the zone tells it from its siblings by.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, strum::IntoStaticStr,
)]
#[strum(serialize_all = "snake_case")]
pub enum Kind {
    /// A DNS record of a zone, by its type, name and content.
    DnsRecord {
        /// The zone's name.
        zone: String,
        /// The record's type, as `A`.
        r#type: String,
        /// The record's name, lower case, without a trailing dot.
        name: String,
        /// The record's content; `None` names the one record of its type at its name: a CNAME,
        /// or a record whose content the provider assigns.
        content: Option<String>,
    },
    /// A setting of a zone, by Cloudflare's id of it.
    Setting {
        /// The zone's name.
        zone: String,
        /// The setting's id, as `ssl`.
        id: String,
    },
    /// The bot management of a zone.
    BotManagement {
        /// The zone's name.
        zone: String,
    },
}

impl Kind {
    /// Returns what the plan and the pass know of the kind. A setting and bot management exist
    /// with their zone.
    pub(crate) fn info(&self) -> &'static Info {
        const DNS_RECORD: Info = Info::new(Step::DnsRecord);
        const SETTING: Info = Info {
            exists: Exists::WithParent,
            ..Info::new(Step::Setting)
        };
        const BOT_MANAGEMENT: Info = Info {
            exists: Exists::WithParent,
            ..Info::new(Step::BotManagement)
        };
        match self {
            Kind::DnsRecord { .. } => &DNS_RECORD,
            Kind::Setting { .. } => &SETTING,
            Kind::BotManagement { .. } => &BOT_MANAGEMENT,
        }
    }

    /// Returns the zone the kind is in.
    fn zone(&self) -> &str {
        match self {
            Kind::DnsRecord { zone, .. }
            | Kind::Setting { zone, .. }
            | Kind::BotManagement { zone } => zone,
        }
    }

    /// Returns whether `self` names `listed`: they are equal, or `self` is a record of the same
    /// zone, type and name whose key leaves out the content.
    pub(crate) fn names(&self, listed: &Kind) -> bool {
        match (self, listed) {
            (
                Kind::DnsRecord {
                    zone,
                    r#type,
                    name,
                    content: None,
                },
                Kind::DnsRecord {
                    zone: listed_zone,
                    r#type: listed_type,
                    name: listed_name,
                    ..
                },
            ) => zone == listed_zone && r#type == listed_type && name == listed_name,
            (
                Kind::DnsRecord {
                    zone,
                    r#type,
                    name,
                    content: Some(content),
                },
                Kind::DnsRecord {
                    zone: listed_zone,
                    r#type: listed_type,
                    name: listed_name,
                    content: Some(listed_content),
                },
            ) => {
                zone == listed_zone
                    && r#type == listed_type
                    && name == listed_name
                    && same_content(r#type, listed_content, content)
            }
            _ => self == listed,
        }
    }

    /// Returns whether `held`, the value of `field` the zone holds, agrees with `declared`: a
    /// record's content as [`same_content`] compares it, a bot management field the zone's plan
    /// does not hold, and any other value as [`agrees`] compares it.
    pub(crate) fn agrees(&self, field: &str, held: Option<&Json>, declared: &Json) -> bool {
        match (self, held) {
            (Kind::DnsRecord { r#type, .. }, Some(Json::String(held))) if field == CONTENT => {
                declared
                    .as_str()
                    .is_some_and(|declared| same_content(r#type, held, declared))
            }
            (Kind::BotManagement { .. }, None) => true,
            (_, Some(held)) => agrees(held, declared),
            (_, None) => false,
        }
    }
}

impl fmt::Display for Kind {
    /// Writes `dns_record/<zone>/<type>/<name>`, then ` <content>` when the key holds it,
    /// `setting/<zone>/<id>` or `bot_management/<zone>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Kind::DnsRecord {
                zone,
                r#type,
                name,
                content,
            } => {
                write!(f, "dns_record/{zone}/{type}/{name}", type = r#type)?;
                match content {
                    Some(content) => write!(f, " {content}"),
                    None => Ok(()),
                }
            }
            Kind::Setting { zone, id } => write!(f, "setting/{zone}/{id}"),
            Kind::BotManagement { zone } => write!(f, "bot_management/{zone}"),
        }
    }
}

/// Returns the content a record's key holds: none for a CNAME, the one record at its name.
fn keyed(r#type: &str, content: &str) -> Option<String> {
    (r#type != "CNAME").then(|| content.to_owned())
}

/// A zone: the records, settings and bot management its directory declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Account {
    /// The zone, by name.
    pub(crate) zones: BTreeMap<String, Zone>,
}

/// `<zone>/default.toml`: the zone's settings and bot management, with the records of its
/// groups.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Zone {
    /// The records of every group.
    #[serde(skip)]
    pub(crate) records: Vec<Record>,
    /// The settings, by Cloudflare's id, each with its value.
    #[serde(default)]
    pub(crate) settings: BTreeMap<String, Json>,
    /// The bot management's fields, by Cloudflare's names.
    pub(crate) bot_management: Option<BTreeMap<String, Json>>,
}

/// `<zone>/<name>.toml`: a group of the zone's records.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Group {
    /// The records.
    records: Vec<Record>,
}

/// A record's type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, strum::Display)]
#[serde(rename_all = "UPPERCASE")]
#[strum(serialize_all = "UPPERCASE")]
pub(crate) enum Type {
    /// An IPv4 address.
    A,
    /// An IPv6 address.
    Aaaa,
    /// An alias of another name.
    Cname,
    /// A mail exchanger.
    Mx,
    /// Text.
    Txt,
}

/// `[[records]]`: a record, in Cloudflare's fields.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    /// The type.
    r#type: Type,
    /// The name, in full, lower case, without a trailing dot.
    name: String,
    /// The content.
    content: String,
    /// The time to live in seconds; 1 is Cloudflare's automatic.
    ttl: Option<u32>,
    /// Whether Cloudflare proxies the name.
    proxied: Option<bool>,
    /// A mail exchanger's priority.
    priority: Option<u16>,
}

impl Account {
    /// Returns the zone `name` declared by `zone`, holding the records of `groups`.
    pub(crate) fn new(
        name: &str,
        mut zone: Zone,
        groups: impl IntoIterator<Item = Group>,
    ) -> Account {
        zone.records
            .extend(groups.into_iter().flat_map(|group| group.records));
        Account {
            zones: BTreeMap::from([(name.to_owned(), zone)]),
        }
    }

    /// Returns the account's error when a record's name is not lower case, ends in a dot, or
    /// lies outside its zone.
    pub(crate) fn validate(&self) -> Result<(), String> {
        for (zone, declared) in &self.zones {
            for record in &declared.records {
                let name = &record.name;
                if *name != normal(name) {
                    return Err(format!(
                        "zone `{zone}`: expected a record's name lower case without a trailing \
                         dot, found `{name}`"
                    ));
                }
                if name != zone && !name.ends_with(&format!(".{zone}")) {
                    return Err(format!(
                        "zone `{zone}`: expected a record's name in the zone, found `{name}`"
                    ));
                }
            }
        }
        Ok(())
    }

    /// Returns the resources the account declares, each with its declared fields.
    pub(crate) fn resources(&self) -> Vec<(Kind, Fields<Json>)> {
        let mut resources = Vec::new();
        for (zone, declared) in &self.zones {
            for record in &declared.records {
                let r#type = record.r#type.to_string();
                let content = keyed(&r#type, &record.content);
                let mut fields = Fields::new();
                if content.is_none() {
                    fields.insert(String::from(CONTENT), Json::from(record.content.clone()));
                }
                let optional = [
                    ("ttl", record.ttl.map(Json::from)),
                    ("proxied", record.proxied.map(Json::from)),
                    ("priority", record.priority.map(Json::from)),
                ];
                fields.extend(
                    optional
                        .into_iter()
                        .filter_map(|(field, value)| Some((String::from(field), value?))),
                );
                let kind = Kind::DnsRecord {
                    zone: zone.clone(),
                    r#type,
                    name: record.name.clone(),
                    content,
                };
                resources.push((kind, fields));
            }
            for (id, value) in &declared.settings {
                let kind = Kind::Setting {
                    zone: zone.clone(),
                    id: id.clone(),
                };
                resources.push((kind, Fields::from([(String::from(VALUE), value.clone())])));
            }
            if let Some(fields) = &declared.bot_management {
                let kind = Kind::BotManagement { zone: zone.clone() };
                resources.push((kind, fields.clone()));
            }
        }
        resources
    }
}

/// A Cloudflare answer: its result, and a list's paging.
#[derive(Debug, Deserialize)]
struct Answer<T> {
    result: T,
    result_info: Option<ResultInfo>,
}

/// A list's paging.
#[derive(Debug, Default, Deserialize)]
struct ResultInfo {
    per_page: Option<u32>,
    total_count: Option<u32>,
    total_pages: Option<u32>,
}

impl ResultInfo {
    /// Returns whether `page`, numbered from 1, is known to be the list's last: by its total
    /// pages, or by its total count and page size. Without either, the list ends at an empty page.
    fn is_last(&self, page: u32) -> bool {
        match (self.total_pages, self.total_count, self.per_page) {
            (Some(pages), ..) => page >= pages,
            (None, Some(total), Some(size)) => page.saturating_mul(size) >= total,
            _ => false,
        }
    }
}

/// A zone, as far as its id and name.
#[derive(Debug, Deserialize)]
struct CloudflareZone {
    id: String,
    name: Option<String>,
}

/// A DNS record, as Cloudflare holds it.
#[derive(Debug, Deserialize)]
struct CloudflareRecord {
    id: String,
    r#type: String,
    name: String,
    content: String,
    ttl: Option<u32>,
    proxied: Option<bool>,
    priority: Option<u16>,
    comment: Option<String>,
}

/// A zone's setting, as Cloudflare holds it.
#[derive(Debug, Deserialize)]
struct CloudflareSetting {
    id: String,
    value: Json,
}

/// One account's client: its token and its zones, and the cluster's mark.
#[derive(Clone)]
pub(crate) struct Client {
    http: reqwest::Client,
    token: SecretString,
    zones: BTreeMap<String, Zone>,
    mark: Mark,
    api: String,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("cloudflare::Client")
            .field("zones", &self.zones.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// Returns a name as records are compared: lower case, without a trailing dot.
fn normal(name: &str) -> String {
    name.trim_end_matches('.').to_lowercase()
}

/// Returns `name` as a full name of `zone`: the zone's name for `@`, and a name outside the zone
/// as a label of it.
fn qualified(zone: &str, name: &str) -> String {
    let name = normal(name);
    if name == "@" {
        zone.to_owned()
    } else if name == zone || name.ends_with(&format!(".{zone}")) {
        name
    } else {
        format!("{name}.{zone}")
    }
}

/// Returns a CNAME's target as it is compared: lower case, without one trailing dot; the root
/// `.` stays.
fn target(content: &str) -> String {
    let lower = content.to_lowercase();
    match lower.strip_suffix('.') {
        Some(stripped) if !stripped.is_empty() => stripped.to_owned(),
        _ => lower,
    }
}

/// Returns the text of quoted character strings, `"a" "b"` as `ab`, or `None` when `content` is
/// not a sequence of quoted strings.
fn unquoted(content: &str) -> Option<String> {
    let mut chars = content.trim().chars().peekable();
    if chars.peek() != Some(&'"') {
        return None;
    }
    let mut text = String::new();
    while chars.peek().is_some() {
        if chars.next() != Some('"') {
            return None;
        }
        loop {
            match chars.next()? {
                '"' => break,
                '\\' => text.push(chars.next()?),
                other => text.push(other),
            }
        }
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
    }
    Some(text)
}

/// Returns a TXT record's text: the concatenation of its quoted strings, or the content itself
/// when it is unquoted.
fn text(content: &str) -> String {
    unquoted(content).unwrap_or_else(|| content.to_owned())
}

/// Returns whether `held` and `declared` are the same content of a record of `type`: CNAME
/// targets ignore case and one trailing dot, TXT contents compare as text whatever their quoting
/// and splitting, AAAA addresses compare as addresses, and any other content compares as written.
fn same_content(r#type: &str, held: &str, declared: &str) -> bool {
    match r#type {
        "CNAME" => target(held) == target(declared),
        "TXT" => text(held) == text(declared),
        "AAAA" => match (held.parse::<Ipv6Addr>(), declared.parse::<Ipv6Addr>()) {
            (Ok(held), Ok(declared)) => held == declared,
            _ => held == declared,
        },
        _ => held == declared,
    }
}

/// Returns whether a held value agrees with a declared one: numbers by value, arrays by element,
/// an object when it holds every field declared of it (a declared null is a field held null or
/// not at all), and any other value by equality.
fn agrees(held: &Json, declared: &Json) -> bool {
    match (held, declared) {
        (Json::Number(held), Json::Number(declared)) => held.as_f64() == declared.as_f64(),
        (Json::Array(held), Json::Array(declared)) => {
            held.len() == declared.len() && held.iter().zip(declared).all(|(h, d)| agrees(h, d))
        }
        (Json::Object(held), Json::Object(declared)) => declared
            .iter()
            .all(|(key, d)| held.get(key).map_or(d.is_null(), |h| agrees(h, d))),
        _ => held == declared,
    }
}

/// Returns the message of a Cloudflare error body: each error's `<code>: <message>`.
fn message(body: &[u8]) -> Option<String> {
    let body: Json = serde_json::from_slice(body).ok()?;
    let errors: Vec<String> = body["errors"]
        .as_array()?
        .iter()
        .map(|error| {
            format!(
                "{}: {}",
                error["code"],
                error["message"].as_str().unwrap_or("")
            )
        })
        .collect();
    Some(errors.join("; "))
}

/// Returns `fields` as a JSON object.
fn object(fields: &Fields<Json>) -> Json {
    Json::Object(fields.clone().into_iter().collect())
}

/// Returns whether a response of `status` with `headers` is sent again: `x-should-retry` decides
/// when present, otherwise 408, 409, 429 and every server error.
fn should_retry(status: StatusCode, headers: &HeaderMap) -> bool {
    match headers.get("x-should-retry").and_then(|v| v.to_str().ok()) {
        Some("true") => true,
        Some("false") => false,
        _ => matches!(status.as_u16(), 408 | 409 | 429) || status.is_server_error(),
    }
}

/// Returns how long to wait before attempt `attempt + 1`: the `Retry-After` seconds when the
/// response names them, otherwise half a second doubled per attempt up to eight seconds, less up
/// to a quarter of it.
fn delay(headers: Option<&HeaderMap>, attempt: u32) -> Duration {
    let named = headers
        .and_then(|headers| headers.get(RETRY_AFTER))
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .map(|seconds| Duration::from_secs_f64(seconds).min(RETRY_AFTER_CEILING));
    named.unwrap_or_else(|| {
        let base = Duration::from_millis(500u64 << attempt.min(8)).min(BACKOFF_CEILING);
        let quarter = u64::try_from(base.as_nanos() / 4)
            .unwrap_or(u64::MAX)
            .max(1);
        let jitter = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| u64::from(elapsed.subsec_nanos()))
            % quarter;
        base - Duration::from_nanos(jitter)
    })
}

/// Sets a proxied record's TTL to automatic, and refuses a proxied record whose declared TTL is
/// another: Cloudflare controls a proxied record's TTL.
fn automatic_when_proxied(body: &mut Json, fields: &Fields<Json>) -> Call<()> {
    if body["proxied"] != Json::Bool(true) {
        return Ok(());
    }
    match fields.get("ttl") {
        Some(ttl) if ttl.as_f64() != Some(1.0) => Err(Failure::Refused(format!(
            "a proxied record's ttl is 1, found {ttl}"
        ))),
        _ => {
            body["ttl"] = Json::from(1);
            Ok(())
        }
    }
}

/// The fields of a held record Cloudflare assigns, which a full overwrite does not carry.
const ASSIGNED: [&str; 9] = [
    "id",
    "zone_id",
    "zone_name",
    "created_on",
    "modified_on",
    "proxiable",
    "meta",
    "comment_modified_on",
    "tags_modified_on",
];

/// Returns the body of the full overwrite of the held record `current` with `fields`: every
/// field it holds but those Cloudflare assigns and those held null, so its comment and tags are
/// kept, then `fields`.
fn overwrite(current: Json, fields: &Fields<Json>) -> Call<Json> {
    let Json::Object(mut held) = current else {
        return Err(Failure::Unknown(String::from(
            "the record read is no object",
        )));
    };
    held.retain(|field, value| !value.is_null() && !ASSIGNED.contains(&field.as_str()));
    held.extend(fields.clone());
    let mut body = Json::Object(held);
    automatic_when_proxied(&mut body, fields)?;
    Ok(body)
}

/// The fields of bot management's answer that the zone's plan assigns and a write does not take.
const BOT_ASSIGNED: [&str; 2] = ["using_latest_model", "stale_zone_configuration"];

/// What one zone's listing reads beside its records.
#[derive(Debug, Default)]
struct Reads {
    settings: bool,
    bot_management: bool,
}

impl Client {
    /// Returns the client of `account` with `token`, marking what it creates with `mark`.
    pub(crate) fn new(account: &Account, token: SecretString, mark: Mark) -> Client {
        Client::at(account, token, mark, API)
    }

    /// Returns the client of `account` against the API at `api`.
    pub(crate) fn at(account: &Account, token: SecretString, mark: Mark, api: &str) -> Client {
        Client {
            http: http::client(),
            token,
            zones: account.zones.clone(),
            mark,
            api: api.to_owned(),
        }
    }

    /// Returns the request of `method` to `path` with `body`.
    fn request(
        &self,
        method: &Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Json>,
    ) -> Call<reqwest::RequestBuilder> {
        let mut authorization = reqwest::header::HeaderValue::try_from(format!(
            "Bearer {}",
            self.token.expose_secret()
        ))
        .map_err(|_| Failure::Refused(String::from("the token is no header value")))?;
        authorization.set_sensitive(true);
        let request = self
            .http
            .request(method.clone(), format!("{}{path}", self.api))
            .query(query)
            .header(AUTHORIZATION, authorization);
        Ok(match body {
            Some(body) => request.json(body),
            None => request,
        })
    }

    /// Sends `method` to `path` with `body` and reads the answer's result as `T`, with the
    /// answer's paging. A response `should_retry` names and a lost connection (but a POST's, which
    /// may have been served) are sent again up to `RETRIES` times, after `delay`.
    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Json>,
    ) -> Call<(T, ResultInfo)> {
        let mut attempt = 0;
        loop {
            let sent = self.request(&method, path, query, body)?.send().await;
            let again = attempt < RETRIES
                && match &sent {
                    Ok(response) => should_retry(response.status(), response.headers()),
                    Err(_) => method != Method::POST,
                };
            if !again {
                let answer: Answer<T> = http::read(sent, message).await?;
                return Ok((answer.result, answer.result_info.unwrap_or_default()));
            }
            let headers = sent.ok().map(|response| response.headers().clone());
            tokio::time::sleep(delay(headers.as_ref(), attempt)).await;
            attempt += 1;
        }
    }

    /// Returns every object of the list at `path`, page by page, until a page is empty or the
    /// answer names it the last.
    async fn list<T: DeserializeOwned>(&self, path: &str) -> Call<Vec<T>> {
        let mut items = Vec::new();
        for page in 1.. {
            let query = [
                ("per_page", PER_PAGE.to_string()),
                ("page", page.to_string()),
            ];
            let (found, info): (Vec<T>, _) = self.call(Method::GET, path, &query, None).await?;
            let empty = found.is_empty();
            items.extend(found);
            if empty || info.is_last(page) {
                break;
            }
        }
        Ok(items)
    }

    /// Returns the id of the zone named `zone`: `None` when no zone has that name, and a refusal
    /// when more than one does.
    async fn lookup(&self, zone: &str) -> Call<Option<String>> {
        let (zones, _): (Vec<CloudflareZone>, _) = self
            .call(Method::GET, "zones", &[("name", zone.to_owned())], None)
            .await?;
        let mut named: Vec<CloudflareZone> = zones
            .into_iter()
            .filter(|found| {
                found
                    .name
                    .as_deref()
                    .is_none_or(|name| normal(name) == zone)
            })
            .collect();
        match named.len() {
            0 => Ok(None),
            1 => Ok(named.pop().map(|found| found.id)),
            found => Err(Failure::Refused(format!(
                "expected exactly one zone `{zone}`, found {found}"
            ))),
        }
    }

    /// Returns the id of the zone `zone`.
    async fn zone(&self, zone: &str) -> Call<String> {
        self.lookup(zone)
            .await?
            .ok_or_else(|| Failure::Refused(format!("the token reaches no zone `{zone}`")))
    }

    /// Returns the records of the zone `zone`, held as `id`, as listed.
    async fn records(&self, zone: &str, id: &str) -> Call<Vec<Listed>> {
        let records: Vec<CloudflareRecord> = self.list(&format!("zones/{id}/dns_records")).await?;
        let mark = self.mark.to_string();
        Ok(records
            .into_iter()
            .map(|record| {
                let name = qualified(zone, &record.name);
                let content = record.content;
                let mut fields =
                    Fields::from([(String::from(CONTENT), Json::from(content.clone()))]);
                let optional = [
                    ("ttl", record.ttl.map(Json::from)),
                    ("proxied", record.proxied.map(Json::from)),
                    ("priority", record.priority.map(Json::from)),
                ];
                fields.extend(
                    optional
                        .into_iter()
                        .filter_map(|(field, value)| Some((String::from(field), value?))),
                );
                Listed {
                    kind: ResourceKind::Cloudflare(Kind::DnsRecord {
                        zone: zone.to_owned(),
                        content: keyed(&record.r#type, &content),
                        r#type: record.r#type,
                        name,
                    }),
                    id: record.id,
                    fields,
                    marked: record.comment.as_deref() == Some(mark.as_str()),
                }
            })
            .collect())
    }

    /// Returns the settings of the zone `zone`, held as `id`, as listed.
    async fn settings(&self, zone: &str, id: &str) -> Call<Vec<Listed>> {
        let path = format!("zones/{id}/settings");
        let (settings, _): (Vec<CloudflareSetting>, _) =
            self.call(Method::GET, &path, &[], None).await?;
        Ok(settings
            .into_iter()
            .map(|setting| {
                let value = setting.value;
                Listed {
                    id: format!("{zone}/{}", setting.id),
                    kind: ResourceKind::Cloudflare(Kind::Setting {
                        zone: zone.to_owned(),
                        id: setting.id,
                    }),
                    fields: Fields::from([(String::from(VALUE), value)]),
                    marked: false,
                }
            })
            .collect())
    }

    /// Returns the bot management of the zone `zone`, held as `id`, as listed: each field the
    /// zone's plan holds, without those answered null.
    async fn bot_management(&self, zone: &str, id: &str) -> Call<Listed> {
        let path = format!("zones/{id}/bot_management");
        let (held, _): (BTreeMap<String, Json>, _) =
            self.call(Method::GET, &path, &[], None).await?;
        let fields: Fields<Json> = held
            .into_iter()
            .filter(|(_, value)| !value.is_null())
            .collect();
        Ok(Listed {
            kind: ResourceKind::Cloudflare(Kind::BotManagement {
                zone: zone.to_owned(),
            }),
            id: id.to_owned(),
            fields,
            marked: false,
        })
    }
}

impl Provider for Client {
    type Kind = Kind;

    fn kind(kind: &ResourceKind) -> Option<&Kind> {
        match kind {
            ResourceKind::Cloudflare(kind) => Some(kind),
            _ => None,
        }
    }

    /// Lists the records of each zone the account declares or `owned` names, and the settings
    /// and bot management of each that declares or owns them. A zone only `owned` names that the
    /// token no longer reaches holds nothing.
    async fn read(&self, owned: &[&Kind]) -> Call<Vec<Listed>> {
        let mut zones: BTreeMap<&str, Reads> = BTreeMap::new();
        for (zone, declared) in &self.zones {
            let reads = zones.entry(zone).or_default();
            reads.settings |= !declared.settings.is_empty();
            reads.bot_management |= declared.bot_management.is_some();
        }
        for kind in owned.iter().copied() {
            let reads = zones.entry(kind.zone()).or_default();
            reads.settings |= matches!(kind, Kind::Setting { .. });
            reads.bot_management |= matches!(kind, Kind::BotManagement { .. });
        }
        let declared: BTreeSet<&str> = self.zones.keys().map(String::as_str).collect();
        let mut listed = Vec::new();
        for (zone, reads) in zones {
            let id = match self.lookup(zone).await? {
                Some(id) => id,
                None if declared.contains(zone) => {
                    return Err(Failure::Refused(format!(
                        "the token reaches no zone `{zone}`"
                    )));
                }
                None => continue,
            };
            listed.extend(self.records(zone, &id).await?);
            if reads.settings {
                listed.extend(self.settings(zone, &id).await?);
            }
            if reads.bot_management {
                listed.push(self.bot_management(zone, &id).await?);
            }
        }
        Ok(listed)
    }

    /// Creates the record `kind` with `fields`, marked, and returns its id. A record's TTL is
    /// automatic and it is unproxied unless declared; a proxied record's TTL is automatic.
    async fn create(&self, _: &mut Context<'_>, kind: &Kind, fields: &Fields<Json>) -> Call<Done> {
        let Kind::DnsRecord {
            zone,
            r#type,
            name,
            content,
        } = kind
        else {
            return Err(Failure::Refused(format!(
                "Cloudflare creates no {} on request",
                <&str>::from(kind)
            )));
        };
        let id = self.zone(zone).await?;
        let mut body = json!({
            "type": r#type,
            "name": name,
            "ttl": 1,
            "proxied": false,
            "comment": self.mark.to_string(),
        });
        if let Some(content) = content {
            body[CONTENT] = Json::from(content.clone());
        }
        for (field, value) in fields {
            body[field.as_str()] = value.clone();
        }
        automatic_when_proxied(&mut body, fields)?;
        let path = format!("zones/{id}/dns_records");
        let (record, _): (CloudflareRecord, _) =
            self.call(Method::POST, &path, &[], Some(&body)).await?;
        Ok(record.id.into())
    }

    /// Sets `fields` of `kind`, held as `id`, and returns its id. A record is overwritten whole:
    /// read, `fields` laid over it, written back. A setting is patched with its value, and bot
    /// management written with `fields`, which it takes in part.
    async fn update(
        &self,
        _: &mut Context<'_>,
        kind: &Kind,
        id: &str,
        fields: &Fields<Json>,
    ) -> Call<Done> {
        let zone = self.zone(kind.zone()).await?;
        match kind {
            Kind::DnsRecord { .. } => {
                let path = format!("zones/{zone}/dns_records/{id}");
                let (current, _): (Json, _) = self.call(Method::GET, &path, &[], None).await?;
                let body = overwrite(current, fields)?;
                let (record, _): (CloudflareRecord, _) =
                    self.call(Method::PUT, &path, &[], Some(&body)).await?;
                Ok(record.id.into())
            }
            Kind::Setting { id: setting, .. } => {
                let value = fields.get(VALUE).ok_or_else(|| {
                    Failure::Refused(format!("setting `{setting}` has no value to set"))
                })?;
                let path = format!("zones/{zone}/settings/{setting}");
                let (_, _): (Json, _) = self
                    .call(Method::PATCH, &path, &[], Some(&json!({ "value": value })))
                    .await?;
                Ok(id.to_owned().into())
            }
            Kind::BotManagement { .. } => {
                let writable: Fields<Json> = fields
                    .iter()
                    .filter(|(field, _)| !BOT_ASSIGNED.contains(&field.as_str()))
                    .map(|(field, value)| (field.clone(), value.clone()))
                    .collect();
                let path = format!("zones/{zone}/bot_management");
                let (_, _): (Json, _) = self
                    .call(Method::PUT, &path, &[], Some(&object(&writable)))
                    .await?;
                Ok(id.to_owned().into())
            }
        }
    }

    /// Writes the cluster's mark on `kind`, held as `id`, where its kind holds one: a record's
    /// comment. Returns its id.
    async fn mark(&self, cx: &mut Context<'_>, kind: &Kind, id: &str) -> Call<Done> {
        let comment = Fields::from([(String::from("comment"), Json::from(self.mark.to_string()))]);
        match kind {
            Kind::DnsRecord { .. } => self.update(cx, kind, id, &comment).await,
            Kind::Setting { .. } | Kind::BotManagement { .. } => Ok(id.to_owned().into()),
        }
    }

    /// Deletes the record `kind`, held as `id`. A setting and bot management exist with their
    /// zone and are not deleted: no call is made, and the resource keeps its last value.
    async fn delete(&self, _: &mut Context<'_>, kind: &Kind, id: &str) -> Call<Done> {
        let Kind::DnsRecord { zone, .. } = kind else {
            return Ok(id.to_owned().into());
        };
        let zone = self.zone(zone).await?;
        let path = format!("zones/{zone}/dns_records/{id}");
        let (_, _): (Json, _) = self.call(Method::DELETE, &path, &[], None).await?;
        Ok(id.to_owned().into())
    }
}

#[cfg(test)]
mod tests {
    use secrecy::SecretString;
    use serde_json::{Value as Json, json};
    use wiremock::matchers::{body_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use std::collections::BTreeMap;

    use super::{
        Account, CONTENT, Client, Failure, Fields, Group, Kind, Mark, Provider as _, ResourceKind,
        ResultInfo, Zone, agrees, text,
    };
    use crate::provider::testing::context;

    const TOKEN: &str = "cloudflare-test-token";

    const DEFAULT: &str = r#"
        settings = { ssl = "strict", browser_cache_ttl = 30, ciphers = ["ECDHE-ECDSA-AES128-GCM-SHA256"] }
        bot-management = { fight_mode = true, sbfm_likely_automated = "allow", ai_agents = { openai_agent = "block" } }
    "#;

    const WEB: &str = r#"
        [[records]]
        type = "CNAME"
        name = "send.012.dev"
        content = "target.example.net"

        [[records]]
        type = "AAAA"
        name = "v6.012.dev"
        content = "2001:db8::1"
    "#;

    const MAIL: &str = r#"
        [[records]]
        type = "TXT"
        name = "012.dev"
        content = "v=spf1 include:_spf.example.net -all"

        [[records]]
        type = "MX"
        name = "012.dev"
        content = "aspmx.l.google.com"
        priority = 0
    "#;

    /// Returns the zone `012.dev` its `default.toml` and its groups' files declare.
    fn account(default: &str, groups: &[&str]) -> Account {
        let groups = groups
            .iter()
            .map(|group| toml::from_str::<Group>(group).expect("a group"));
        Account::new("012.dev", toml::from_str(default).expect("a zone"), groups)
    }

    fn mark() -> Mark {
        Mark::new(
            "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb"
                .parse()
                .expect("an id"),
        )
    }

    fn client(server: &MockServer) -> Client {
        let account = account(DEFAULT, &[WEB, MAIL]);
        Client::at(
            &account,
            SecretString::from(TOKEN),
            mark(),
            &format!("{}/", server.uri()),
        )
    }

    /// Returns the client of the zone with an empty `default.toml`, whose reads list the zone's
    /// records alone.
    fn records_client(server: &MockServer) -> Client {
        Client::at(
            &account("", &[WEB, MAIL]),
            SecretString::from(TOKEN),
            mark(),
            &format!("{}/", server.uri()),
        )
    }

    fn answer(result: Json) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({
            "success": true, "errors": [], "messages": [], "result": result,
        }))
    }

    /// Returns a list's one page, as Cloudflare answers it: the result and its paging.
    fn page(result: Json) -> ResponseTemplate {
        let count = result.as_array().map_or(0, Vec::len);
        ResponseTemplate::new(200).set_body_json(json!({
            "success": true, "errors": [], "messages": [], "result": result,
            "result_info": { "page": 1, "per_page": 100, "count": count, "total_count": count,
                             "total_pages": 1 },
        }))
    }

    fn failure(status: u16, code: u32, message: &str) -> ResponseTemplate {
        ResponseTemplate::new(status).set_body_json(json!({
            "success": false, "errors": [{ "code": code, "message": message }],
            "messages": [], "result": null,
        }))
    }

    async fn zone(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/zones"))
            .and(query_param("name", "012.dev"))
            .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
            .respond_with(answer(json!([{ "id": "z1", "name": "012.dev" }])))
            .mount(server)
            .await;
    }

    fn kind(r#type: &str, name: &str, content: Option<&str>) -> Kind {
        Kind::DnsRecord {
            zone: "012.dev".into(),
            r#type: r#type.into(),
            name: name.into(),
            content: content.map(str::to_owned),
        }
    }

    fn fields(value: Json) -> Fields<Json> {
        serde_json::from_value(value).expect("fields")
    }

    #[test]
    fn a_list_ends_at_its_total_pages_its_total_count_or_an_empty_page() {
        let info = |value: Json| -> ResultInfo { serde_json::from_value(value).expect("paging") };
        assert!(!info(json!({"total_pages": 2})).is_last(1));
        assert!(info(json!({"total_pages": 2})).is_last(2));
        let counted = info(json!({"per_page": 100, "total_count": 250}));
        assert!(!counted.is_last(2));
        assert!(counted.is_last(3));
        assert!(!ResultInfo::default().is_last(1));
    }

    #[test]
    fn txt_text_joins_quoted_strings_and_leaves_an_unquoted_content() {
        assert_eq!(
            text(r#""v=spf1 " "include:x -all""#),
            "v=spf1 include:x -all"
        );
        assert_eq!(text(r#""a\"b""#), "a\"b");
        assert_eq!(text("plain text"), "plain text");
        assert_eq!(text(r#""open"#), r#""open"#);
        assert_eq!(text(r#""a" b"#), r#""a" b"#);
    }

    #[test]
    fn a_held_value_agrees_by_number_element_and_declared_field() {
        assert!(agrees(&json!(30.0), &json!(30)));
        assert!(!agrees(&json!(31), &json!(30)));
        assert!(agrees(&json!(["a", 1.0]), &json!(["a", 1])));
        assert!(!agrees(&json!(["a"]), &json!(["a", "b"])));
        assert!(agrees(
            &json!({"openai_agent": "block", "muse": "block"}),
            &json!({"openai_agent": "block"})
        ));
        assert!(!agrees(
            &json!({"muse": "block"}),
            &json!({"openai_agent": "block"})
        ));
        assert!(agrees(&json!({}), &json!({"openai_agent": null})));
    }

    #[tokio::test]
    async fn a_zone_is_found_by_name_and_exactly_one_matches() {
        for (found, expected) in [(0, "reaches no zone"), (2, "exactly one zone")] {
            let server = MockServer::start().await;
            let zones: Vec<Json> = (0..found)
                .map(|n| json!({ "id": format!("z{n}"), "name": "012.dev" }))
                .collect();
            Mock::given(method("GET"))
                .and(path("/zones"))
                .and(query_param("name", "012.dev"))
                .respond_with(answer(Json::from(zones)))
                .expect(1)
                .mount(&server)
                .await;
            let Err(Failure::Refused(message)) = client(&server).read(&[]).await else {
                panic!("{found} zones read");
            };
            assert!(message.contains(expected), "{message}");
        }
    }

    #[tokio::test]
    async fn an_owned_zone_the_token_does_not_reach_holds_nothing() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/zones"))
            .and(query_param("name", "gone.dev"))
            .respond_with(answer(json!([])))
            .expect(1)
            .mount(&server)
            .await;
        let account = Account {
            zones: BTreeMap::new(),
        };
        let client = Client::at(
            &account,
            SecretString::from(TOKEN),
            mark(),
            &format!("{}/", server.uri()),
        );
        let owned = Kind::BotManagement {
            zone: "gone.dev".into(),
        };
        assert!(client.read(&[&owned]).await.expect("read").is_empty());
    }

    #[tokio::test]
    async fn a_listing_pages_until_an_empty_page() {
        let server = MockServer::start().await;
        zone(&server).await;
        for (page, result) in [
            (
                1,
                json!([{ "id": "1", "type": "A", "name": "a.012.dev", "content": "192.0.2.1" }]),
            ),
            (
                2,
                json!([{ "id": "2", "type": "A", "name": "b.012.dev", "content": "192.0.2.2" }]),
            ),
            (3, json!([])),
        ] {
            Mock::given(method("GET"))
                .and(path("/zones/z1/dns_records"))
                .and(query_param("per_page", "100"))
                .and(query_param("page", page.to_string()))
                .respond_with(answer(result))
                .expect(1)
                .mount(&server)
                .await;
        }
        let held = records_client(&server).read(&[]).await.expect("read");
        let ids: Vec<&str> = held.iter().map(|listed| listed.id.as_str()).collect();
        assert_eq!(ids, ["1", "2"]);
    }

    #[tokio::test]
    async fn a_record_name_is_read_in_full_lower_case_without_a_dot() {
        let server = MockServer::start().await;
        zone(&server).await;
        Mock::given(method("GET"))
            .and(path("/zones/z1/dns_records"))
            .respond_with(page(json!([
                { "id": "1", "type": "A", "name": "Cloud.012.dev.", "content": "192.0.2.1" },
                { "id": "2", "type": "A", "name": "www", "content": "192.0.2.2" },
                { "id": "3", "type": "A", "name": "@", "content": "192.0.2.3" },
                { "id": "4", "type": "A", "name": "012.dev", "content": "192.0.2.4" },
            ])))
            .mount(&server)
            .await;
        let held = records_client(&server).read(&[]).await.expect("read");
        let names: Vec<String> = held
            .iter()
            .filter_map(|listed| match &listed.kind {
                ResourceKind::Cloudflare(Kind::DnsRecord { name, .. }) => Some(name.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            names,
            ["cloud.012.dev", "www.012.dev", "012.dev", "012.dev"]
        );
    }

    #[tokio::test]
    async fn content_written_another_way_agrees_with_its_declaration() {
        let server = MockServer::start().await;
        zone(&server).await;
        Mock::given(method("GET"))
            .and(path("/zones/z1/dns_records"))
            .respond_with(page(json!([
                { "id": "1", "type": "CNAME", "name": "send.012.dev",
                  "content": "Target.Example.NET.", "ttl": 1, "proxied": false },
                { "id": "2", "type": "TXT", "name": "012.dev",
                  "content": "\"v=spf1 \" \"include:_spf.example.net -all\"" },
                { "id": "3", "type": "AAAA", "name": "v6.012.dev",
                  "content": "2001:0db8:0000:0000:0000:0000:0000:0001" },
                { "id": "4", "type": "MX", "name": "012.dev",
                  "content": "aspmx.l.google.com", "priority": 0, "ttl": 1 },
                { "id": "5", "type": "CNAME", "name": "other.012.dev", "content": "Other.Example." },
            ])))
            .mount(&server)
            .await;
        let held = records_client(&server).read(&[]).await.expect("read");
        let by_id = |id: &str| held.iter().find(|listed| listed.id == id).expect("listed");
        let agrees = |id: &str, declared: &str| {
            let ResourceKind::Cloudflare(kind) = &by_id(id).kind else {
                panic!("a Cloudflare kind");
            };
            kind.agrees(CONTENT, by_id(id).fields.get(CONTENT), &json!(declared))
        };
        assert_eq!(by_id("1").fields["content"], "Target.Example.NET.");
        assert!(agrees("1", "target.example.net"));
        assert!(agrees("2", "v=spf1 include:_spf.example.net -all"));
        assert!(agrees("3", "2001:db8::1"));
        assert!(!agrees("5", "target.example.net"));
        let declared = kind(
            "TXT",
            "012.dev",
            Some("v=spf1 include:_spf.example.net -all"),
        );
        let ResourceKind::Cloudflare(listed) = &by_id("2").kind else {
            panic!("a Cloudflare kind");
        };
        assert!(declared.names(listed));
        assert_eq!(by_id("4").fields["priority"], 0);
        assert_eq!(by_id("4").fields["ttl"], 1);
    }

    #[tokio::test]
    async fn a_record_is_marked_by_its_comment() {
        let server = MockServer::start().await;
        zone(&server).await;
        let comment = mark().to_string();
        Mock::given(method("GET"))
            .and(path("/zones/z1/dns_records"))
            .respond_with(page(json!([
                { "id": "1", "type": "A", "name": "a.012.dev", "content": "192.0.2.1", "comment": comment },
                { "id": "2", "type": "A", "name": "b.012.dev", "content": "192.0.2.2", "comment": "" },
                { "id": "3", "type": "A", "name": "c.012.dev", "content": "192.0.2.3", "comment": null },
            ])))
            .mount(&server)
            .await;
        let held = records_client(&server).read(&[]).await.expect("read");
        let marked: Vec<bool> = held.iter().map(|listed| listed.marked).collect();
        assert_eq!(marked, [true, false, false]);
    }

    #[tokio::test]
    async fn a_record_is_created_marked_with_an_automatic_ttl_unproxied() {
        let server = MockServer::start().await;
        zone(&server).await;
        Mock::given(method("POST"))
            .and(path("/zones/z1/dns_records"))
            .and(body_json(json!({
                "type": "MX", "name": "012.dev", "content": "aspmx.l.google.com", "ttl": 1,
                "proxied": false, "comment": mark().to_string(), "priority": 0,
            })))
            .respond_with(answer(json!({
                "id": "m1", "type": "MX", "name": "012.dev", "content": "aspmx.l.google.com",
            })))
            .expect(1)
            .mount(&server)
            .await;
        let id = client(&server)
            .create(
                &mut context(),
                &kind("MX", "012.dev", Some("aspmx.l.google.com")),
                &fields(json!({ "priority": 0 })),
            )
            .await
            .map(|done| done.id)
            .expect("created");
        assert_eq!(id, "m1");
    }

    #[tokio::test]
    async fn a_proxied_record_takes_ttl_one_and_refuses_another() {
        let server = MockServer::start().await;
        zone(&server).await;
        Mock::given(method("POST"))
            .and(path("/zones/z1/dns_records"))
            .and(body_json(json!({
                "type": "A", "name": "www.012.dev", "content": "192.0.2.1", "ttl": 1,
                "proxied": true, "comment": mark().to_string(),
            })))
            .respond_with(answer(json!({
                "id": "a1", "type": "A", "name": "www.012.dev", "content": "192.0.2.1",
            })))
            .expect(1)
            .mount(&server)
            .await;
        let client = client(&server);
        let record = kind("A", "www.012.dev", Some("192.0.2.1"));
        client
            .create(&mut context(), &record, &fields(json!({ "proxied": true })))
            .await
            .map(|done| done.id)
            .expect("created");
        let refused = client
            .create(
                &mut context(),
                &record,
                &fields(json!({ "proxied": true, "ttl": 300 })),
            )
            .await
            .map(|done| done.id);
        assert!(matches!(refused, Err(Failure::Refused(message)) if message.contains("ttl")));
        let received = server.received_requests().await.expect("requests");
        assert_eq!(
            received
                .iter()
                .filter(|request| request.method.as_str() == "POST")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn an_update_overwrites_the_record_whole_keeping_its_comment_and_tags() {
        let server = MockServer::start().await;
        zone(&server).await;
        let comment = mark().to_string();
        Mock::given(method("GET"))
            .and(path("/zones/z1/dns_records/r1"))
            .respond_with(answer(json!({
                "id": "r1", "zone_id": "z1", "zone_name": "012.dev", "type": "A",
                "name": "cloud.012.dev", "content": "192.0.2.1", "ttl": 300, "proxied": false,
                "comment": comment, "tags": ["env:prod"], "priority": null,
                "created_on": "2026-01-01T00:00:00Z", "modified_on": "2026-01-02T00:00:00Z",
                "proxiable": true, "meta": {}, "comment_modified_on": null, "tags_modified_on": null,
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/zones/z1/dns_records/r1"))
            .and(body_json(json!({
                "type": "A", "name": "cloud.012.dev", "content": "192.0.2.1", "ttl": 3600,
                "proxied": false, "comment": comment, "tags": ["env:prod"],
            })))
            .respond_with(answer(json!({
                "id": "r1", "type": "A", "name": "cloud.012.dev", "content": "192.0.2.1",
            })))
            .expect(1)
            .mount(&server)
            .await;
        let id = client(&server)
            .update(
                &mut context(),
                &kind("A", "cloud.012.dev", Some("192.0.2.1")),
                "r1",
                &fields(json!({ "ttl": 3600 })),
            )
            .await
            .map(|done| done.id)
            .expect("updated");
        assert_eq!(id, "r1");
    }

    #[tokio::test]
    async fn a_null_comment_is_left_out_and_an_empty_tag_set_is_kept() {
        let server = MockServer::start().await;
        zone(&server).await;
        Mock::given(method("GET"))
            .and(path("/zones/z1/dns_records/r2"))
            .respond_with(answer(json!({
                "id": "r2", "type": "CNAME", "name": "send.012.dev", "content": "target.example.net",
                "ttl": 1, "proxied": false, "comment": null, "tags": [],
            })))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/zones/z1/dns_records/r2"))
            .and(body_json(json!({
                "type": "CNAME", "name": "send.012.dev", "content": "target.example.net",
                "ttl": 1, "proxied": false, "tags": [], "comment": mark().to_string(),
            })))
            .respond_with(answer(json!({
                "id": "r2", "type": "CNAME", "name": "send.012.dev", "content": "target.example.net",
            })))
            .expect(1)
            .mount(&server)
            .await;
        let id = client(&server)
            .mark(&mut context(), &kind("CNAME", "send.012.dev", None), "r2")
            .await
            .map(|done| done.id)
            .expect("marked");
        assert_eq!(id, "r2");
    }

    #[tokio::test]
    async fn proxying_an_update_sets_an_automatic_ttl() {
        let server = MockServer::start().await;
        zone(&server).await;
        Mock::given(method("GET"))
            .and(path("/zones/z1/dns_records/r3"))
            .respond_with(answer(json!({
                "id": "r3", "type": "A", "name": "www.012.dev", "content": "192.0.2.1",
                "ttl": 300, "proxied": false,
            })))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/zones/z1/dns_records/r3"))
            .and(body_json(json!({
                "type": "A", "name": "www.012.dev", "content": "192.0.2.1", "ttl": 1, "proxied": true,
            })))
            .respond_with(answer(json!({
                "id": "r3", "type": "A", "name": "www.012.dev", "content": "192.0.2.1",
            })))
            .expect(1)
            .mount(&server)
            .await;
        client(&server)
            .update(
                &mut context(),
                &kind("A", "www.012.dev", Some("192.0.2.1")),
                "r3",
                &fields(json!({ "proxied": true })),
            )
            .await
            .map(|done| done.id)
            .expect("updated");
    }

    #[tokio::test]
    async fn a_record_is_deleted_by_its_id() {
        let server = MockServer::start().await;
        zone(&server).await;
        Mock::given(method("DELETE"))
            .and(path("/zones/z1/dns_records/r4"))
            .respond_with(answer(json!({ "id": "r4" })))
            .expect(1)
            .mount(&server)
            .await;
        let id = client(&server)
            .delete(
                &mut context(),
                &kind("A", "old.012.dev", Some("192.0.2.9")),
                "r4",
            )
            .await
            .map(|done| done.id)
            .expect("deleted");
        assert_eq!(id, "r4");
    }

    #[tokio::test]
    async fn a_throttled_request_waits_the_retry_after_and_is_sent_again() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/zones"))
            .respond_with(failure(429, 971, "slow down").insert_header("retry-after", "0"))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/zones"))
            .respond_with(answer(json!([{ "id": "z1", "name": "012.dev" }])))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/zones/z1/dns_records"))
            .respond_with(answer(json!([])))
            .mount(&server)
            .await;
        assert!(records_client(&server).read(&[]).await.is_ok());
    }

    #[tokio::test]
    async fn a_server_error_is_sent_again_twice_and_then_unknown() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/zones"))
            .respond_with(failure(503, 1000, "unavailable").insert_header("retry-after", "0"))
            .expect(3)
            .mount(&server)
            .await;
        assert!(matches!(
            client(&server).read(&[]).await,
            Err(Failure::Unknown(message)) if message.contains("503")
        ));
    }

    #[tokio::test]
    async fn a_conflict_retries_and_a_refusal_does_not() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/zones"))
            .respond_with(failure(403, 9109, "Invalid access token"))
            .expect(1)
            .mount(&server)
            .await;
        let Err(Failure::Refused(message)) = client(&server).read(&[]).await else {
            panic!("a refusal");
        };
        assert_eq!(message, "403: 9109: Invalid access token");

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/zones"))
            .respond_with(failure(409, 1, "conflict").insert_header("retry-after", "0"))
            .expect(3)
            .mount(&server)
            .await;
        assert!(client(&server).read(&[]).await.is_err());

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/zones"))
            .respond_with(failure(500, 1, "no").insert_header("x-should-retry", "false"))
            .expect(1)
            .mount(&server)
            .await;
        assert!(client(&server).read(&[]).await.is_err());
    }

    #[tokio::test]
    async fn a_setting_is_patched_with_its_typed_value() {
        let server = MockServer::start().await;
        zone(&server).await;
        for (id, value) in [
            ("ssl", json!("strict")),
            ("browser_cache_ttl", json!(30)),
            ("ciphers", json!(["ECDHE-ECDSA-AES128-GCM-SHA256"])),
            ("nel", json!({ "enabled": true })),
        ] {
            Mock::given(method("PATCH"))
                .and(path(format!("/zones/z1/settings/{id}")))
                .and(body_json(json!({ "value": value })))
                .respond_with(answer(json!({ "id": id, "value": value })))
                .expect(1)
                .mount(&server)
                .await;
            let kind = Kind::Setting {
                zone: "012.dev".into(),
                id: id.into(),
            };
            let held = client(&server)
                .update(
                    &mut context(),
                    &kind,
                    &format!("012.dev/{id}"),
                    &fields(json!({ "value": value })),
                )
                .await
                .map(|done| done.id)
                .expect("patched");
            assert_eq!(held, format!("012.dev/{id}"));
        }
    }

    #[tokio::test]
    async fn a_setting_the_plan_forbids_surfaces_the_apis_error() {
        let server = MockServer::start().await;
        zone(&server).await;
        Mock::given(method("PATCH"))
            .and(path("/zones/z1/settings/prefetch_preload"))
            .respond_with(failure(
                403,
                1015,
                "You do not have permission to change this setting",
            ))
            .expect(1)
            .mount(&server)
            .await;
        let kind = Kind::Setting {
            zone: "012.dev".into(),
            id: "prefetch_preload".into(),
        };
        let failed = client(&server)
            .update(
                &mut context(),
                &kind,
                "012.dev/prefetch_preload",
                &fields(json!({ "value": "on" })),
            )
            .await
            .map(|done| done.id);
        assert_eq!(
            failed,
            Err(Failure::Refused(String::from(
                "403: 1015: You do not have permission to change this setting"
            )))
        );
    }

    #[tokio::test]
    async fn a_setting_and_bot_management_are_never_deleted() {
        let server = MockServer::start().await;
        let client = client(&server);
        let setting = Kind::Setting {
            zone: "012.dev".into(),
            id: "ssl".into(),
        };
        let bot = Kind::BotManagement {
            zone: "012.dev".into(),
        };
        assert_eq!(
            client
                .delete(&mut context(), &setting, "012.dev/ssl")
                .await
                .map(|done| done.id)
                .as_deref(),
            Ok("012.dev/ssl")
        );
        assert_eq!(
            client
                .delete(&mut context(), &bot, "z1")
                .await
                .map(|done| done.id)
                .as_deref(),
            Ok("z1")
        );
        assert!(
            server
                .received_requests()
                .await
                .expect("requests")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_setting_written_another_way_agrees_with_its_declaration() {
        let server = MockServer::start().await;
        zone(&server).await;
        Mock::given(method("GET"))
            .and(path("/zones/z1/dns_records"))
            .respond_with(answer(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/zones/z1/settings"))
            .respond_with(answer(json!([
                { "id": "ssl", "value": "full", "editable": true },
                { "id": "browser_cache_ttl", "value": 30.0, "editable": true },
                { "id": "ciphers", "value": ["ECDHE-ECDSA-AES128-GCM-SHA256"], "editable": false },
            ])))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/zones/z1/bot_management"))
            .respond_with(answer(json!({})))
            .mount(&server)
            .await;
        let held = client(&server).read(&[]).await.expect("read");
        let value = |id: &str| {
            held.iter()
                .find(|listed| listed.id == format!("012.dev/{id}"))
                .expect("listed")
                .fields["value"]
                .clone()
        };
        let setting = |id: &str| Kind::Setting {
            zone: "012.dev".into(),
            id: id.into(),
        };
        let agrees =
            |id: &str, declared: Json| setting(id).agrees("value", Some(&value(id)), &declared);
        assert_eq!(value("browser_cache_ttl"), json!(30.0));
        assert!(agrees("browser_cache_ttl", json!(30)));
        assert!(agrees("ciphers", json!(["ECDHE-ECDSA-AES128-GCM-SHA256"])));
        assert!(!agrees("ssl", json!("strict")));
    }

    #[tokio::test]
    async fn bot_management_is_put_and_a_plan_limited_field_is_no_drift() {
        let server = MockServer::start().await;
        zone(&server).await;
        Mock::given(method("GET"))
            .and(path("/zones/z1/dns_records"))
            .respond_with(answer(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/zones/z1/settings"))
            .respond_with(answer(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/zones/z1/bot_management"))
            .respond_with(answer(json!({
                "fight_mode": false, "sbfm_likely_automated": null, "enable_js": true,
                "ai_agents": { "openai_agent": "block", "muse": "disabled" },
                "using_latest_model": true,
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/zones/z1/bot_management"))
            .and(body_json(json!({ "fight_mode": true })))
            .respond_with(answer(json!({ "fight_mode": true })))
            .expect(1)
            .mount(&server)
            .await;
        let client = client(&server);
        let held = client.read(&[]).await.expect("read");
        let bot = held
            .iter()
            .find(|listed| {
                matches!(
                    listed.kind,
                    ResourceKind::Cloudflare(Kind::BotManagement { .. })
                )
            })
            .expect("bot management");
        assert_eq!(bot.id, "z1");
        assert!(!bot.fields.contains_key("sbfm_likely_automated"));
        let kind = Kind::BotManagement {
            zone: "012.dev".into(),
        };
        let agrees =
            |field: &str, declared: Json| kind.agrees(field, bot.fields.get(field), &declared);
        assert!(agrees("sbfm_likely_automated", json!("allow")));
        assert!(agrees("ai_agents", json!({ "openai_agent": "block" })));
        assert!(!agrees("fight_mode", json!(true)));
        let id = client
            .update(
                &mut context(),
                &kind,
                "z1",
                &fields(json!({ "fight_mode": true, "using_latest_model": true })),
            )
            .await
            .map(|done| done.id)
            .expect("put");
        assert_eq!(id, "z1");
    }

    #[test]
    fn a_key_without_content_names_any_content() {
        let record = |content: Option<&str>| kind("A", "cloud.012.dev", content);
        assert!(record(None).names(&record(Some("203.0.113.7"))));
        assert!(record(Some("203.0.113.7")).names(&record(Some("203.0.113.7"))));
        assert!(!record(Some("203.0.113.8")).names(&record(Some("203.0.113.7"))));
        assert!(!record(Some("203.0.113.7")).names(&record(None)));
    }

    #[test]
    fn a_record_is_keyed_by_its_content_except_a_cname() {
        let account = account(DEFAULT, &[WEB, MAIL]);
        account.validate().expect("valid");
        let lines: Vec<String> = account
            .resources()
            .iter()
            .map(|(kind, fields)| {
                format!("{kind} {}", serde_json::to_string(fields).expect("json"))
            })
            .collect();
        assert_eq!(
            lines,
            [
                r#"dns_record/012.dev/CNAME/send.012.dev {"content":"target.example.net"}"#,
                r#"dns_record/012.dev/AAAA/v6.012.dev 2001:db8::1 {}"#,
                r#"dns_record/012.dev/TXT/012.dev v=spf1 include:_spf.example.net -all {}"#,
                r#"dns_record/012.dev/MX/012.dev aspmx.l.google.com {"priority":0}"#,
                r#"setting/012.dev/browser_cache_ttl {"value":30}"#,
                r#"setting/012.dev/ciphers {"value":["ECDHE-ECDSA-AES128-GCM-SHA256"]}"#,
                r#"setting/012.dev/ssl {"value":"strict"}"#,
                r#"bot_management/012.dev {"ai_agents":{"openai_agent":"block"},"fight_mode":true,"sbfm_likely_automated":"allow"}"#,
            ]
        );
    }

    #[test]
    fn a_record_outside_its_zone_or_in_upper_case_is_refused() {
        for name in ["mail.example.org", "Mail.012.dev", "mail.012.dev."] {
            let group =
                format!("[[records]]\ntype = \"A\"\nname = \"{name}\"\ncontent = \"203.0.113.7\"");
            assert!(account("", &[&group]).validate().is_err(), "{name}");
        }
        for group in [
            "[[records]]\ntype = \"A\"\nname = \"012.dev\"\ncontent = \"x\"\ncomment = \"c\"",
            "[[records]]\ntype = \"SRV\"\nname = \"012.dev\"\ncontent = \"x\"",
            "[zones.\"012.dev\"]\nsettings = {}",
        ] {
            assert!(toml::from_str::<Group>(group).is_err(), "{group}");
        }
        assert!(toml::from_str::<Zone>("[[records]]\ntype = \"A\"").is_err());
    }
}
