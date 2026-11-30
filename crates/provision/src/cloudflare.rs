//! `cloudflare`: the DNS records, settings and bot management of the zones an account declares.
//!
//! An account is `providers/cloudflare/<account>.toml`, which names its zones, and its token is
//! an API token with Zone Read and DNS Write on them, and Zone Settings Write and Bot Management
//! Write on a zone that declares either. A zone is found by its name; belmont creates and deletes
//! no zone.
//!
//! ```toml
//! [zones."012.dev"]
//! settings = { ssl = "strict", always_use_https = "on" }
//! bot-management = { fight_mode = false }
//!
//! [[zones."012.dev".records]]
//! type     = "MX"
//! name     = "012.dev"
//! content  = "aspmx.l.google.com"
//! priority = 1
//! ttl      = 3600
//! ```
//!
//! A record is identified by its type, name and content, and a CNAME, the one record at its
//! name, by its type and name. A record's `comment` holds the cluster's id.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use reqwest::Method;
use secrecy::{ExposeSecret as _, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::Mark;
use crate::http::{self, Call, Failure};
use crate::plan::{Fields, Listed};
use crate::record::Kind as ResourceKind;

/// Cloudflare's API.
const API: &str = "https://api.cloudflare.com/client/v4/";

/// The field a record holds its content in.
pub(crate) const CONTENT: &str = "content";

/// The field a setting holds its value in.
const VALUE: &str = "value";

/// How many objects one page of a list holds.
const PER_PAGE: u32 = 100;

/// A Cloudflare resource, with the name the zone tells it from its siblings by.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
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
    /// Returns the kind's name: `dns_record`, `setting` or `bot_management`.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Kind::DnsRecord { .. } => "dns_record",
            Kind::Setting { .. } => "setting",
            Kind::BotManagement { .. } => "bot_management",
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
            _ => self == listed,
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

/// `providers/cloudflare/<account>.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Account {
    /// The zones, by name.
    pub(crate) zones: BTreeMap<String, Zone>,
}

/// `[zones."<zone>"]`: a zone, with the records, settings and bot management it declares.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Zone {
    /// The records.
    #[serde(default)]
    pub(crate) records: Vec<Record>,
    /// The settings, by Cloudflare's id, each with its value.
    #[serde(default)]
    pub(crate) settings: BTreeMap<String, Json>,
    /// The bot management's fields, by Cloudflare's names.
    pub(crate) bot_management: Option<BTreeMap<String, Json>>,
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

/// `[[zones."<zone>".records]]`: a record, in Cloudflare's fields.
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
    /// Returns whether `page`, numbered from 1, is the list's last: by its total pages, or by its
    /// total count and page size.
    fn is_last(&self, page: u32) -> bool {
        match (self.total_pages, self.total_count, self.per_page) {
            (Some(pages), ..) => page >= pages,
            (None, Some(total), Some(size)) => page.saturating_mul(size) >= total,
            _ => true,
        }
    }
}

/// A zone, as far as its id.
#[derive(Debug, Deserialize)]
struct CloudflareZone {
    id: String,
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
        f.debug_struct("Client")
            .field("zones", &self.zones.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// Returns a name as records are compared: lower case, without a trailing dot.
fn normal(name: &str) -> String {
    name.trim_end_matches('.').to_lowercase()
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

    /// Sends `method` to `path` with `body` and reads the answer's result as `T`, with the
    /// answer's paging.
    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Json>,
    ) -> Call<(T, ResultInfo)> {
        let mut authorization = reqwest::header::HeaderValue::try_from(format!(
            "Bearer {}",
            self.token.expose_secret()
        ))
        .map_err(|_| Failure::Refused(String::from("the token is no header value")))?;
        authorization.set_sensitive(true);
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.api))
            .query(query)
            .header(reqwest::header::AUTHORIZATION, authorization);
        if let Some(body) = body {
            request = request.json(body);
        }
        let answer: Answer<T> = http::read(request.send().await, message).await?;
        Ok((answer.result, answer.result_info.unwrap_or_default()))
    }

    /// Returns every object of the list at `path`, page by page.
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

    /// Returns the id of the zone `zone`, or `None` when the token reaches no such zone.
    async fn lookup(&self, zone: &str) -> Call<Option<String>> {
        let (zones, _): (Vec<CloudflareZone>, _) = self
            .call(Method::GET, "zones", &[("name", zone.to_owned())], None)
            .await?;
        Ok(zones.into_iter().next().map(|zone| zone.id))
    }

    /// Returns the id of the zone `zone`.
    async fn zone(&self, zone: &str) -> Call<String> {
        self.lookup(zone)
            .await?
            .ok_or_else(|| Failure::Refused(format!("the token reaches no zone `{zone}`")))
    }

    /// Lists the records of each zone the account declares or `owned` names, and the settings
    /// and bot management of each that declares or owns them. A zone only `owned` names that the
    /// token no longer reaches holds nothing.
    pub(crate) async fn read<'a>(
        &self,
        owned: impl IntoIterator<Item = &'a Kind>,
    ) -> Call<Vec<Listed>> {
        let mut zones: BTreeMap<&str, Reads> = BTreeMap::new();
        for (zone, declared) in &self.zones {
            let reads = zones.entry(zone).or_default();
            reads.settings |= !declared.settings.is_empty();
            reads.bot_management |= declared.bot_management.is_some();
        }
        for kind in owned {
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
            let records: Vec<CloudflareRecord> =
                self.list(&format!("zones/{id}/dns_records")).await?;
            let mark = self.mark.to_string();
            listed.extend(records.into_iter().map(|record| {
                let mut fields =
                    Fields::from([(String::from(CONTENT), Json::from(record.content.clone()))]);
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
                        content: keyed(&record.r#type, &record.content),
                        r#type: record.r#type,
                        name: normal(&record.name),
                    }),
                    id: record.id,
                    fields,
                    marked: record.comment.as_deref() == Some(mark.as_str()),
                }
            }));
            if reads.settings {
                let path = format!("zones/{id}/settings");
                let (settings, _): (Vec<CloudflareSetting>, _) =
                    self.call(Method::GET, &path, &[], None).await?;
                listed.extend(settings.into_iter().map(|setting| Listed {
                    id: format!("{zone}/{}", setting.id),
                    kind: ResourceKind::Cloudflare(Kind::Setting {
                        zone: zone.to_owned(),
                        id: setting.id,
                    }),
                    fields: Fields::from([(String::from(VALUE), setting.value)]),
                    marked: false,
                }));
            }
            if reads.bot_management {
                let path = format!("zones/{id}/bot_management");
                let (held, _): (BTreeMap<String, Json>, _) =
                    self.call(Method::GET, &path, &[], None).await?;
                listed.push(Listed {
                    kind: ResourceKind::Cloudflare(Kind::BotManagement {
                        zone: zone.to_owned(),
                    }),
                    id: id.clone(),
                    fields: held,
                    marked: false,
                });
            }
        }
        Ok(listed)
    }

    /// Creates the record `kind` with `fields`, marked, and returns its id. A record's TTL is
    /// automatic and it is unproxied unless declared.
    pub(crate) async fn create(&self, kind: &Kind, fields: &Fields<Json>) -> Call<String> {
        let Kind::DnsRecord {
            zone,
            r#type,
            name,
            content,
        } = kind
        else {
            return Err(Failure::Refused(format!(
                "Cloudflare creates no {} on request",
                kind.name()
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
        let path = format!("zones/{id}/dns_records");
        let (record, _): (CloudflareRecord, _) =
            self.call(Method::POST, &path, &[], Some(&body)).await?;
        Ok(record.id)
    }

    /// Sets `fields` of `kind`, held as `id`, and returns its id.
    pub(crate) async fn update(
        &self,
        kind: &Kind,
        id: &str,
        fields: &Fields<Json>,
    ) -> Call<String> {
        let zone = self.zone(kind.zone()).await?;
        match kind {
            Kind::DnsRecord { .. } => {
                let path = format!("zones/{zone}/dns_records/{id}");
                let (record, _): (CloudflareRecord, _) = self
                    .call(Method::PATCH, &path, &[], Some(&object(fields)))
                    .await?;
                Ok(record.id)
            }
            Kind::Setting { id: setting, .. } => {
                let path = format!("zones/{zone}/settings/{setting}");
                let value = fields.get(VALUE).cloned().unwrap_or_default();
                let (_, _): (Json, _) = self
                    .call(Method::PATCH, &path, &[], Some(&json!({ "value": value })))
                    .await?;
                Ok(id.to_owned())
            }
            Kind::BotManagement { .. } => {
                let path = format!("zones/{zone}/bot_management");
                let (_, _): (Json, _) = self
                    .call(Method::PUT, &path, &[], Some(&object(fields)))
                    .await?;
                Ok(id.to_owned())
            }
        }
    }

    /// Writes the cluster's mark on `kind`, held as `id`, where its kind holds one: a record's
    /// comment. Returns its id.
    pub(crate) async fn mark(&self, kind: &Kind, id: &str) -> Call<String> {
        let comment = Fields::from([(String::from("comment"), Json::from(self.mark.to_string()))]);
        match kind {
            Kind::DnsRecord { .. } => self.update(kind, id, &comment).await,
            Kind::Setting { .. } | Kind::BotManagement { .. } => Ok(id.to_owned()),
        }
    }

    /// Deletes the record `kind`, held as `id`.
    pub(crate) async fn delete(&self, kind: &Kind, id: &str) -> Call<String> {
        let Kind::DnsRecord { zone, .. } = kind else {
            return Err(Failure::Refused(format!(
                "Cloudflare deletes no {} on request",
                kind.name()
            )));
        };
        let zone = self.zone(zone).await?;
        let path = format!("zones/{zone}/dns_records/{id}");
        let (_, _): (Json, _) = self.call(Method::DELETE, &path, &[], None).await?;
        Ok(id.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Account, Kind, ResultInfo};

    fn info(value: serde_json::Value) -> ResultInfo {
        serde_json::from_value(value).expect("paging")
    }

    #[test]
    fn a_list_ends_at_its_total_pages_or_its_total_count() {
        assert!(!info(json!({"total_pages": 2})).is_last(1));
        assert!(info(json!({"total_pages": 2})).is_last(2));
        let counted = info(json!({"per_page": 100, "total_count": 250}));
        assert!(!counted.is_last(2));
        assert!(counted.is_last(3));
        assert!(ResultInfo::default().is_last(1));
    }

    #[test]
    fn a_record_is_keyed_by_its_content_except_a_cname() {
        let account: Account = toml::from_str(
            r#"
            [zones."012.dev"]
            settings = { ssl = "strict" }
            bot-management = { fight_mode = false }

            [[zones."012.dev".records]]
            type = "MX"
            name = "012.dev"
            content = "aspmx.l.google.com"
            priority = 1
            ttl = 3600

            [[zones."012.dev".records]]
            type = "CNAME"
            name = "send.012.dev"
            content = "send.example.net"
            "#,
        )
        .expect("an account");
        account.validate().expect("valid");
        let resources = account.resources();
        let lines: Vec<String> = resources
            .iter()
            .map(|(kind, fields)| {
                format!("{kind} {}", serde_json::to_string(fields).expect("json"))
            })
            .collect();
        assert_eq!(
            lines,
            [
                r#"dns_record/012.dev/MX/012.dev aspmx.l.google.com {"priority":1,"ttl":3600}"#,
                r#"dns_record/012.dev/CNAME/send.012.dev {"content":"send.example.net"}"#,
                r#"setting/012.dev/ssl {"value":"strict"}"#,
                r#"bot_management/012.dev {"fight_mode":false}"#,
            ]
        );
    }

    #[test]
    fn a_key_without_content_names_any_content() {
        let record = |content: Option<&str>| Kind::DnsRecord {
            zone: "012.dev".into(),
            r#type: "A".into(),
            name: "cloud.012.dev".into(),
            content: content.map(str::to_owned),
        };
        assert!(record(None).names(&record(Some("203.0.113.7"))));
        assert!(record(Some("203.0.113.7")).names(&record(Some("203.0.113.7"))));
        assert!(!record(Some("203.0.113.8")).names(&record(Some("203.0.113.7"))));
        assert!(!record(Some("203.0.113.7")).names(&record(None)));
    }

    #[test]
    fn a_record_outside_its_zone_or_in_upper_case_is_refused() {
        for name in ["mail.example.org", "Mail.012.dev", "mail.012.dev."] {
            let account: Account = toml::from_str(&format!(
                "[[zones.\"012.dev\".records]]\ntype = \"A\"\nname = \"{name}\"\ncontent = \"203.0.113.7\""
            ))
            .expect("an account");
            assert!(account.validate().is_err(), "{name}");
        }
        assert!(
            toml::from_str::<Account>(
                "[[zones.\"012.dev\".records]]\ntype = \"A\"\nname = \"012.dev\"\ncontent = \"x\"\ncomment = \"c\""
            )
            .is_err()
        );
        assert!(
            toml::from_str::<Account>(
                "[[zones.\"012.dev\".records]]\ntype = \"SRV\"\nname = \"012.dev\"\ncontent = \"x\""
            )
            .is_err()
        );
    }
}
