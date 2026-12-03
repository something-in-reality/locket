//! `cloudflare`: the DNS records, settings and bot management of a zone, and the R2 buckets of
//! the Cloudflare account.
//!
//! An account is a zone, `accounts/cloudflare/<zone>.toml`, or the Cloudflare account itself,
//! `accounts/cloudflare/<account-id>.toml`, named by its 32-digit hexadecimal id, which holds its
//! R2 buckets ([`r2`]). A zone's file holds the zone's settings and bot management alone, and
//! refuses `[[records]]`. The provider's token, `accounts/cloudflare/token.secret`, is an API
//! token with Zone Read and DNS Write on every zone, Zone Settings Write and Bot Management Write
//! on a zone that declares either, and Workers R2 Storage Write on an account that declares a
//! bucket. A zone is found by its name, in Punycode where it has Unicode labels; locket creates
//! and deletes no zone.
//!
//! ```toml
//! # accounts/cloudflare/012.dev.toml
//! settings = { ssl = "strict", always_use_https = "on" }
//! bot-management = { fight_mode = false, ai_training = "block" }
//! ```
//!
//! A zone's records are stated by what uses each name: a host's `locket.dns` and `locket.names`,
//! and the `locket.dns` of the locket's own modules ([`Declared::with_requirements`]). Each is
//! marked as its locket's by its comment, `locket <id> <host>` of a host's and `locket <id>` of
//! the locket's own ([`mark`](crate::mark)). A zone's client reads the records no comment marks and those its
//! own locket marks, with their comment, and leaves those another locket marks unlisted, so each
//! locket of a chain holds a zone to its own statements; a record nothing states is removed.
//!
//! [`Declared::with_requirements`]: crate::Declared::with_requirements
//!
//! A record is identified by its type, name and content. Where the zone declares at most one
//! record of a type at a name and holds at most one, the record is identified by its type and
//! name alone, and its content is a field: a changed content is an update of the held record.
//! A name declares at most one CNAME.
//!
//! A held record's name is read in full, lower case, without a trailing dot, its Unicode labels
//! in Punycode as Cloudflare holds them, and its content as the zone holds it. A declared name
//! may write its labels in Unicode. [`Kind::agrees`] compares a held value with a declared one:
//! the host name of a CNAME, MX, NS or PTR up to case and one trailing dot, a TXT up to quoting
//! and splitting into 255-byte strings, an AAAA up to address notation, a setting's value as
//! JSON, and a bot management field the zone's plan does not hold as agreeing. A declared record
//! is refused where Cloudflare's API refuses it whatever the zone's plan: `proxied = true` of a
//! type it does not proxy or with a TTL other than 1, and a TTL or a priority outside its range.
//! A record is changed by overwriting it whole, so its comment and tags are kept; a proxied
//! record's TTL is 1. A setting is patched with its typed value and never deleted, and read by
//! its id where the zone's list leaves it out. Bot management takes the fields Cloudflare's reference names
//! writable, each with the values it lists ([`BotManagement`]), and is put with the fields that
//! change alone, `ai_agents` with its held agents under the declared ones. A zone on
//! Cloudflare's per-category AI controls accepts `ai_bots_protection` and keeps its held value,
//! which the pass reports as a failure of the change. A client looks its zone up once. A
//! request is sent again as [`http::retry`] says.

use std::fmt;

use reqwest::{Method, RequestBuilder};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use serde_json::{Value as Json, json};
use tokio::sync::OnceCell;

use crate::http::{self, Call, Failure, Unseen};
use crate::kind::{self, Exists, Info, Step};
use crate::plan::{Fields, Listed, Listing};
use crate::provider::{DynProvider, Provider};
use crate::resource::Kind as ResourceKind;

mod dns;
pub mod kinds;
pub mod r2;
mod zone;

pub use dns::Record;
pub use dns::Type;
pub(crate) use dns::{COMMENT, COMMENT_LENGTH, CONTENT};
use dns::{PROXIED, automatic_when_proxied, normal, overwrite, same_content};
pub use kinds::Cloudflare;
pub(crate) use zone::Zone;
use zone::{VALUE, agrees, bot_body, held_bot_management};

pub(crate) use r2::Account;

/// Cloudflare's API.
const API: &str = "https://api.cloudflare.com/client/v4/";

/// How many objects one page of a list holds.
const PER_PAGE: u32 = 100;

/// A Cloudflare resource of a zone, with the name the zone tells it from its siblings by.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
pub enum Kind {
    /// A DNS record of the zone, by its type, name and content.
    DnsRecord {
        /// The record's type, as `A`.
        r#type: String,
        /// The record's name, lower case, without a trailing dot, in Punycode.
        name: String,
        /// The record's content; `None` names the one record of its type at its name.
        content: Option<String>,
    },
    /// A setting of the zone, by Cloudflare's id of it.
    Setting {
        /// The setting's id, as `ssl`.
        id: String,
    },
    /// The bot management of the zone.
    BotManagement,
}

impl kind::Kind for Kind {
    /// Returns what the plan and the pass know of the kind. A setting and bot management exist
    /// with their zone.
    fn info(&self) -> &'static Info {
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
            Kind::BotManagement => &BOT_MANAGEMENT,
        }
    }

    /// Returns what a record declares where its declaration leaves it out: an automatic TTL,
    /// unproxied and unmarked, as Cloudflare creates a record. A record proxied, given a TTL, or
    /// left a host's mark, outside locket is then a change.
    fn defaults(&self) -> Fields<Json> {
        match self {
            Kind::DnsRecord { .. } => Fields::from([
                (String::from("ttl"), Json::from(1)),
                (String::from(PROXIED), Json::from(false)),
                (String::from(COMMENT), Json::Null),
            ]),
            Kind::Setting { .. } | Kind::BotManagement => Fields::new(),
        }
    }

    /// Returns whether `self` names `listed`: they are equal, or both are records of one type
    /// and name whose contents are the same, or whose declared key leaves out the content.
    fn names(&self, listed: &Kind) -> bool {
        match (self, listed) {
            (
                Kind::DnsRecord {
                    r#type,
                    name,
                    content,
                },
                Kind::DnsRecord {
                    r#type: listed_type,
                    name: listed_name,
                    content: listed_content,
                },
            ) if r#type == listed_type && name == listed_name => match (content, listed_content) {
                (None, _) => true,
                (Some(content), Some(listed)) => same_content(r#type, listed, content),
                (Some(_), None) => false,
            },
            _ => self == listed,
        }
    }

    /// Returns a record's key without its content, its type and name, with its content as the
    /// field it holds.
    fn discriminator(&self) -> Option<(Kind, String, Json)> {
        let Kind::DnsRecord {
            r#type,
            name,
            content: Some(content),
        } = self
        else {
            return None;
        };
        let key = Kind::DnsRecord {
            r#type: r#type.clone(),
            name: name.clone(),
            content: None,
        };
        Some((key, String::from(CONTENT), Json::from(content.clone())))
    }

    /// Returns whether `held`, the value of `field` the zone holds, agrees with `declared`: a
    /// record's content as [`same_content`] compares it, and any other value as [`agrees`]
    /// compares it.
    fn agrees(&self, field: &str, held: Option<&Json>, declared: &Json) -> bool {
        match (self, held) {
            (Kind::DnsRecord { r#type, .. }, Some(Json::String(held))) if field == CONTENT => {
                declared
                    .as_str()
                    .is_some_and(|declared| same_content(r#type, held, declared))
            }
            (_, Some(held)) => agrees(held, declared),
            (_, None) => false,
        }
    }
}

impl fmt::Display for Kind {
    /// Writes `dns_record/<type>/<name>`, then ` <content>` when the key holds it,
    /// `setting/<id>` or `bot_management`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Kind::DnsRecord {
                r#type,
                name,
                content,
            } => {
                write!(f, "dns_record/{type}/{name}", type = r#type)?;
                if let Some(content) = content {
                    write!(f, " {content}")?;
                }
                Ok(())
            }
            Kind::Setting { id } => write!(f, "setting/{id}"),
            Kind::BotManagement => f.write_str("bot_management"),
        }
    }
}

/// An account file of `accounts/cloudflare/`, parsed: a zone, or the Cloudflare account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Directory {
    /// `<zone>.toml`: the zone's settings and bot management.
    Zone(Zone),
    /// `<account-id>.toml`: the account's buckets.
    Account(Account),
}

impl Directory {
    /// Returns the resources the file declares, each with its declared fields.
    pub(crate) fn resources(&self) -> Vec<(ResourceKind, Fields<Json>)> {
        match self {
            Directory::Zone(zone) => zone
                .resources()
                .into_iter()
                .map(|(kind, fields)| (ResourceKind::Cloudflare(kind), fields))
                .collect(),
            Directory::Account(account) => account
                .resources()
                .into_iter()
                .map(|(kind, fields)| (ResourceKind::R2(kind), fields))
                .collect(),
        }
    }

    /// Returns the client of the account `name` with `token`; a zone's reads the records the
    /// locket `owner` marks, and none marked without one.
    pub(crate) fn client(
        &self,
        name: &str,
        token: SecretString,
        owner: Option<&str>,
    ) -> Box<dyn DynProvider> {
        self.client_at(name, token, owner, API)
    }

    /// Returns the client of the account `name` with `token` and `owner`, against the API at
    /// `api`.
    pub(crate) fn client_at(
        &self,
        name: &str,
        token: SecretString,
        owner: Option<&str>,
        api: &str,
    ) -> Box<dyn DynProvider> {
        match self {
            Directory::Zone(_) => Box::new(Client::at(name, token, api).owned_by(owner)),
            Directory::Account(account) => Box::new(r2::Client::at(name, account, token, api)),
        }
    }
}

/// A Cloudflare answer: its result, and a list's paging, beside its success and messages.
#[derive(Debug, Deserialize)]
struct Answer<T> {
    result: T,
    result_info: Option<ResultInfo>,
}

impl<T: http::Answer> http::Answer for Answer<T> {
    const IGNORED: &'static [&'static str] = &["success", "errors", "messages"];

    fn ignore(value: &mut Json) {
        http::without(value, Self::IGNORED);
        if let Some(result) = value.get_mut("result") {
            T::ignore(result);
        }
        if let Some(info) = value.get_mut("result_info") {
            ResultInfo::ignore(info);
        }
    }
}

/// A list's paging.
#[derive(Debug, Default, Deserialize)]
struct ResultInfo {
    per_page: Option<u32>,
    total_count: Option<u32>,
    total_pages: Option<u32>,
}

impl http::Answer for ResultInfo {
    const IGNORED: &'static [&'static str] = &["page", "count"];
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

impl http::Answer for CloudflareZone {}

/// One account's client: its token, its zone, whose id it looks up once, and the id of the
/// locket whose marked records it reads.
pub(crate) struct Client {
    http: reqwest::Client,
    token: SecretString,
    zone: String,
    id: OnceCell<String>,
    api: String,
    owner: Option<String>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("cloudflare::Client")
            .field("zone", &self.zone)
            .finish_non_exhaustive()
    }
}

/// Cloudflare's API, which a zone's client and the account's call alike.
pub(super) struct Api;

impl http::Api for Api {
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
}

impl Client {
    /// Returns the client of the zone `zone` against the API at `api`.
    pub(crate) fn at(zone: &str, token: SecretString, api: &str) -> Client {
        Client {
            http: http::client(),
            token,
            zone: zone.to_owned(),
            id: OnceCell::new(),
            api: api.to_owned(),
            owner: None,
        }
    }

    /// Returns the client reading the records `owner`, a locket's id, marks.
    pub(crate) fn owned_by(self, owner: Option<&str>) -> Client {
        Client {
            owner: owner.map(str::to_owned),
            ..self
        }
    }

    /// Returns the request of `method` to `path` of the API, carrying the token.
    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let url = format!("{}{path}", self.api);
        self.http
            .request(method, url)
            .bearer_auth(self.token.expose_secret())
    }

    /// Sends `request` as [`http::call`] does, and reads the answer's result as `T`, with the
    /// answer's paging and the paths of its members locket does not read.
    async fn send<T: http::Answer>(request: RequestBuilder) -> Call<(T, ResultInfo, Unseen)> {
        let (answer, unseen): (Answer<T>, _) = http::call::<Api, _>(request).await?;
        let info = answer.result_info.unwrap_or_default();
        Ok((answer.result, info, unseen))
    }

    /// Returns every object of the list at `path`, page by page, until a page is empty or the
    /// answer names it the last, with the paths of the pages' members locket does not read.
    async fn list<T: http::Answer>(&self, path: &str) -> Call<(Vec<T>, Unseen)> {
        let mut items = Vec::new();
        let mut unseen = Unseen::new();
        for page in 1.. {
            let query = [
                ("per_page", PER_PAGE.to_string()),
                ("page", page.to_string()),
            ];
            let request = self.request(Method::GET, path).query(&query);
            let (found, info, unread): (Vec<T>, _, _) = Client::send(request).await?;
            unseen.extend(unread);
            let empty = found.is_empty();
            items.extend(found);
            if empty || info.is_last(page) {
                break;
            }
        }
        Ok((items, unseen))
    }

    /// Returns the id of the zone named as the client's: a refusal when the token reaches no zone
    /// of that name or more than one.
    async fn lookup(&self) -> Call<String> {
        let zone = &self.zone;
        let request = self.request(Method::GET, "zones").query(&[("name", zone)]);
        let (zones, _, _): (Vec<CloudflareZone>, _, _) = Client::send(request).await?;
        let named: Vec<CloudflareZone> = zones
            .into_iter()
            .filter(|found| {
                found
                    .name
                    .as_deref()
                    .is_none_or(|name| normal(name) == *zone)
            })
            .collect();
        match named.as_slice() {
            [] => Err(Failure::Refused(format!("zone `{zone}` not found"))),
            [found] => Ok(found.id.clone()),
            found => Err(Failure::Refused(format!(
                "duplicate zone `{zone}`: {} found",
                found.len()
            ))),
        }
    }

    /// Returns the id of the client's zone, looked up by the first call that needs it.
    async fn zone_id(&self) -> Call<&str> {
        self.id
            .get_or_try_init(|| self.lookup())
            .await
            .map(String::as_str)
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

    /// Lists the zone's records, and its settings and bot management when `scope` names a kind
    /// of them. A zone the token does not reach fails the read.
    async fn read(&self, scope: &[&Kind]) -> Call<Listing> {
        let id = self.zone_id().await?;
        let mut listing = self.records(id).await?;
        let declared: Vec<&str> = scope
            .iter()
            .filter_map(|kind| match kind {
                Kind::Setting { id } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        if !declared.is_empty() {
            listing.extend([self.settings(id, &declared).await?]);
        }
        if scope.iter().any(|kind| matches!(kind, Kind::BotManagement)) {
            listing.extend([self.bot_management(id).await?]);
        }
        Ok(listing)
    }

    /// Creates the record `kind` with `fields`, which hold the kind's defaults, and returns the
    /// record Cloudflare answers. A proxied record's TTL is automatic.
    async fn create(&self, kind: &Kind, fields: &Fields<Json>) -> Call<Listed> {
        let Kind::DnsRecord {
            r#type,
            name,
            content,
        } = kind
        else {
            unreachable!(
                "a setting and bot management exist with their zone (`Exists::WithParent`)"
            );
        };
        let id = self.zone_id().await?;
        let mut body = json!({
            "type": r#type,
            "name": name,
        });
        if let Some(content) = content {
            body[CONTENT] = Json::from(content.clone());
        }
        for (field, value) in fields.iter().filter(|(_, value)| !value.is_null()) {
            body[field.as_str()] = value.clone();
        }
        automatic_when_proxied(&mut body);
        let path = format!("zones/{id}/dns_records");
        let request = self.request(Method::POST, &path).json(&body);
        let (created, _, _) = Client::send(request).await?;
        Ok(self.record(created))
    }

    /// Sets `fields` of `kind`, held as `held`, and returns it as Cloudflare answers it. A record
    /// is overwritten whole: read, `fields` laid over it, written back. A setting is patched with
    /// its value. Bot management is put with `fields` alone, as [`bot_body`] builds it.
    async fn update(&self, kind: &Kind, held: &Listed, fields: &Fields<Json>) -> Call<Listed> {
        let zone = self.zone_id().await?;
        let id = &held.id;
        match kind {
            Kind::DnsRecord { .. } => {
                let path = format!("zones/{zone}/dns_records/{id}");
                let (current, _, _): (Json, _, _) =
                    Client::send(self.request(Method::GET, &path)).await?;
                let body = overwrite(current, fields)?;
                let request = self.request(Method::PUT, &path).json(&body);
                let (updated, _, _) = Client::send(request).await?;
                Ok(self.record(updated))
            }
            Kind::Setting { id: setting, .. } => {
                let value = fields.get(VALUE).ok_or_else(|| {
                    Failure::Refused(format!("missing `value` of setting `{setting}`"))
                })?;
                let path = format!("zones/{zone}/settings/{setting}");
                let request = self
                    .request(Method::PATCH, &path)
                    .json(&json!({ "value": value }));
                let (updated, _, _) = Client::send(request).await?;
                Ok(self.setting(updated))
            }
            Kind::BotManagement => {
                let path = format!("zones/{zone}/bot_management");
                let body = bot_body(&held.fields, fields);
                let request = self.request(Method::PUT, &path).json(&body);
                let (updated, _, _) = Client::send(request).await?;
                Ok(held_bot_management(id, updated))
            }
        }
    }

    /// Deletes the record `kind`, held as `id`.
    async fn delete(&self, kind: &Kind, id: &str) -> Call<()> {
        if let Kind::Setting { .. } | Kind::BotManagement = kind {
            unreachable!(
                "a setting and bot management exist with their zone (`Exists::WithParent`)"
            );
        }
        let zone = self.zone_id().await?;
        let path = format!("zones/{zone}/dns_records/{id}");
        let (_, _, _): (Json, _, _) = Client::send(self.request(Method::DELETE, &path)).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
