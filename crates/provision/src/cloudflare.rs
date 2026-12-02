//! `cloudflare`: the DNS records, settings and bot management of a zone, and the R2 buckets of
//! the Cloudflare account.
//!
//! An account is a zone, `accounts/cloudflare/<zone>/`, or the Cloudflare account itself,
//! `accounts/cloudflare/<account-id>/`, named by its 32-digit hexadecimal id, which holds its R2
//! buckets ([`r2`]). A zone's `default.toml` holds the zone's settings and bot management, and
//! each other `<name>.toml` a group of its records; a group's name is for people and is no part
//! of a record's identity. The provider's token, `accounts/cloudflare/token.secret`, is an API
//! token with Zone Read and DNS Write on every zone, Zone Settings Write and Bot Management Write
//! on a zone that declares either, and Workers R2 Storage Write on an account that declares a
//! bucket. A zone is found by its name, in Punycode where it has Unicode labels; locket creates
//! and deletes no zone.
//!
//! ```toml
//! # accounts/cloudflare/012.dev/default.toml
//! settings = { ssl = "strict", always_use_https = "on" }
//! bot-management = { fight_mode = false, ai_training = "block" }
//!
//! # accounts/cloudflare/012.dev/mail.toml
//! [[records]]
//! type     = "MX"
//! name     = "012.dev"
//! content  = "aspmx.l.google.com"
//! priority = 1
//! ttl      = 3600
//! ```
//!
//! A locket's hosts add records to a zone ([`Declared::with_requirements`]), each marked as
//! the host's by its comment, `locket <id> <host>` ([`mark`]). A zone's client reads the records
//! no comment marks, which the zone's files hold, and those its own locket marks, with their
//! comment; it leaves those another locket marks unlisted, so each locket of a chain holds a zone
//! to its own hosts.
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

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::Ipv6Addr;
use std::ops::RangeInclusive;

use reqwest::{Method, RequestBuilder};
use secrecy::{ExposeSecret as _, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};
use tokio::sync::OnceCell;

use crate::http::{self, Call, Failure, Unseen};
use crate::kind::{self, Exists, Info, Step};
use crate::plan::{Fields, Listed, Listing, fields};
use crate::provider::{DynProvider, Provider};
use crate::resource::Kind as ResourceKind;

pub mod r2;

pub(crate) use r2::{Account, Bucket};

/// Cloudflare's API.
const API: &str = "https://api.cloudflare.com/client/v4/";

/// The field a record holds its content in.
pub(crate) const CONTENT: &str = "content";

/// The field that says whether Cloudflare proxies a record's name.
const PROXIED: &str = "proxied";

/// The field a record's comment is held in, which marks a record a locket's host derives.
pub(crate) const COMMENT: &str = "comment";

/// The start of a comment that marks a record a locket's host derives.
const MARK: &str = "locket ";

/// The most characters Cloudflare holds of a record's comment on any plan.
pub(crate) const COMMENT_LENGTH: usize = 100;

/// Returns the comment that marks a record as derived by `host` of the locket `id`:
/// `locket <id> <host>`.
pub(crate) fn mark(id: &str, host: &str) -> String {
    format!("{MARK}{id} {host}")
}

/// Returns the locket id and the host `comment` marks a record as derived by, when it is a mark.
pub(crate) fn marked(comment: &str) -> Option<(&str, &str)> {
    comment.strip_prefix(MARK)?.split_once(' ')
}

/// The field a setting holds its value in.
const VALUE: &str = "value";

/// How many objects one page of a list holds.
const PER_PAGE: u32 = 100;

/// The record types Cloudflare proxies.
const PROXIABLE: [Type; 3] = [Type::A, Type::Aaaa, Type::Cname];

/// The widest range of TTLs in seconds a record takes besides 1, Cloudflare's automatic: 30 to
/// 86400 on an Enterprise zone, from 60 on any other, whose plan locket does not read.
const TTL: RangeInclusive<i64> = 30..=86_400;

/// The priorities a record takes.
const PRIORITY: RangeInclusive<i64> = 0..=65_535;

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

/// An account directory of `accounts/cloudflare/`, parsed: a zone, or the Cloudflare account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Directory {
    /// `<zone>/`: the zone's settings, bot management and records.
    Zone(Zone),
    /// `<account-id>/`: the account's buckets.
    Account(Account),
}

impl Directory {
    /// Returns the resources the directory declares, each with its declared fields.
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

    /// Returns the client of the directory `name` with `token`; a zone's reads the records the
    /// locket `owner` marks, and none marked without one.
    pub(crate) fn client(
        &self,
        name: &str,
        token: SecretString,
        owner: Option<&str>,
    ) -> Box<dyn DynProvider> {
        self.client_at(name, token, owner, API)
    }

    /// Returns the client of the directory `name` with `token` and `owner`, against the API at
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

/// `<zone>/default.toml`: the zone's settings and bot management, with the records of its
/// groups.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Zone {
    /// The records of every group, each with its group's name.
    #[serde(skip)]
    pub(crate) records: Vec<(String, Record)>,
    /// The settings, by Cloudflare's id, each with its value.
    #[serde(default)]
    pub(crate) settings: BTreeMap<String, Json>,
    /// The bot management's fields.
    pub(crate) bot_management: Option<BotManagement>,
}

/// `bot-management`: the fields of the zone's bot management Cloudflare's reference names
/// writable, by its names, each with the values it lists. A field left out is kept as held.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BotManagement {
    /// Bot Fight Mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    fight_mode: Option<bool>,
    /// JavaScript detections.
    #[serde(skip_serializing_if = "Option::is_none")]
    enable_js: Option<bool>,
    /// JavaScript detection results submitted through the API.
    #[serde(skip_serializing_if = "Option::is_none")]
    jsd_api_results_enabled: Option<bool>,
    /// The managed rule against AI scrapers and crawlers.
    #[serde(skip_serializing_if = "Option::is_none")]
    ai_bots_protection: Option<AiAction>,
    /// The robots.txt policy for AI model training bots.
    #[serde(skip_serializing_if = "Option::is_none")]
    ai_training: Option<AiTraining>,
    /// The robots.txt policy for AI search bots.
    #[serde(skip_serializing_if = "Option::is_none")]
    ai_search: Option<AiAction>,
    /// The robots.txt policy for AI assistant and agent bots.
    #[serde(skip_serializing_if = "Option::is_none")]
    ai_user: Option<AiAction>,
    /// The action on each personal AI agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    ai_agents: Option<AiAgents>,
    /// The rule against content bots with low bot scores.
    #[serde(skip_serializing_if = "Option::is_none")]
    content_bots_protection: Option<ContentBotsProtection>,
    /// The link maze for AI scrapers and crawlers.
    #[serde(skip_serializing_if = "Option::is_none")]
    crawler_protection: Option<CrawlerProtection>,
    /// The robots.txt Cloudflare manages, prepended to the zone's own.
    #[serde(skip_serializing_if = "Option::is_none")]
    is_robots_txt_managed: Option<bool>,
    /// Bot Preference Sync: robots.txt served from the AI search, user and training settings.
    #[serde(skip_serializing_if = "Option::is_none")]
    bot_preference_sync_enabled: Option<bool>,
    /// The Robots Access Control License variant.
    #[serde(skip_serializing_if = "Option::is_none")]
    cf_robots_variant: Option<CfRobotsVariant>,
    /// The zone's opt-out of AI bots managed-rule updates.
    #[serde(skip_serializing_if = "Option::is_none")]
    ai_bots_migration_opt_out: Option<bool>,
    /// Super Bot Fight Mode's protections tuned for WordPress.
    #[serde(skip_serializing_if = "Option::is_none")]
    optimize_wordpress: Option<bool>,
    /// Super Bot Fight Mode's action on definitely automated requests.
    #[serde(skip_serializing_if = "Option::is_none")]
    sbfm_definitely_automated: Option<SbfmAction>,
    /// Super Bot Fight Mode's action on likely automated requests.
    #[serde(skip_serializing_if = "Option::is_none")]
    sbfm_likely_automated: Option<SbfmAction>,
    /// Super Bot Fight Mode's static resource protection.
    #[serde(skip_serializing_if = "Option::is_none")]
    sbfm_static_resource_protection: Option<bool>,
    /// Super Bot Fight Mode's action on verified bots.
    #[serde(skip_serializing_if = "Option::is_none")]
    sbfm_verified_bots: Option<SbfmVerifiedBots>,
    /// Bot Management's move to each new detection model.
    #[serde(skip_serializing_if = "Option::is_none")]
    auto_update_model: Option<bool>,
    /// Bot Management's cookie on end-user devices.
    #[serde(skip_serializing_if = "Option::is_none")]
    bm_cookie_enabled: Option<bool>,
    /// Bot Management's session score tracking, suppressed.
    #[serde(skip_serializing_if = "Option::is_none")]
    suppress_session_score: Option<bool>,
}

/// `ai_agents`: the action on each personal AI agent Cloudflare supports. An agent left out is
/// kept as held.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AiAgents {
    #[serde(skip_serializing_if = "Option::is_none")]
    anthropic_agent: Option<AiAction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    google_agent: Option<AiAction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    instinct: Option<AiAction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    muse: Option<AiAction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    openai_agent: Option<AiAction>,
}

/// The action on AI bots of `ai_bots_protection`, `ai_search`, `ai_user` and each of `ai_agents`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AiAction {
    Disabled,
    Block,
    OnlyOnAdPages,
}

/// The robots.txt policy of `ai_training`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AiTraining {
    Disabled,
    Disallow,
    Block,
    OnlyOnAdPages,
}

/// `content_bots_protection`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ContentBotsProtection {
    Block,
    Disabled,
}

/// `crawler_protection`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CrawlerProtection {
    Enabled,
    Disabled,
}

/// `cf_robots_variant`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CfRobotsVariant {
    Off,
    PolicyOnly,
}

/// Super Bot Fight Mode's action on automated requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SbfmAction {
    Allow,
    Block,
    ManagedChallenge,
}

/// `sbfm_verified_bots`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SbfmVerifiedBots {
    Allow,
    Block,
}

/// `<zone>/<name>.toml`: a group of the zone's records.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Group {
    /// The records.
    pub(crate) records: Vec<Record>,
}

/// A record's type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, strum::Display)]
#[serde(rename_all = "UPPERCASE")]
#[strum(serialize_all = "UPPERCASE")]
pub enum Type {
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
    pub(crate) r#type: Type,
    /// The name, in full, lower case, without a trailing dot; its labels may be Unicode.
    pub(crate) name: String,
    /// The content.
    pub(crate) content: String,
    /// The time to live in seconds, as written; 1 is Cloudflare's automatic.
    ttl: Option<i64>,
    /// Whether Cloudflare proxies the name.
    proxied: Option<bool>,
    /// A mail exchanger's priority, as written.
    priority: Option<i64>,
}

impl Record {
    /// Returns the record a host declares: `type` at `name` holding `content`, with `priority`,
    /// an automatic TTL, unproxied.
    pub(crate) fn derived(
        r#type: Type,
        name: &crate::dns::Domain,
        content: String,
        priority: Option<u16>,
    ) -> Record {
        Record {
            r#type,
            name: name.to_string(),
            content,
            ttl: None,
            proxied: None,
            priority: priority.map(i64::from),
        }
    }

    /// Returns the resource the record declares, with its declared fields: its content written
    /// as compared, a host name as [`host`] writes it.
    pub(crate) fn resource(&self) -> (Kind, Fields<Json>) {
        let r#type = self.r#type.to_string();
        let written = if hostname(&r#type) {
            host(&self.content)
        } else {
            self.content.clone()
        };
        let optional = [
            ("ttl", self.ttl.map(Json::from)),
            (PROXIED, self.proxied.map(Json::from)),
            ("priority", self.priority.map(Json::from)),
        ];
        let fields = optional
            .into_iter()
            .filter_map(|(field, value)| Some((String::from(field), value?)))
            .collect();
        let kind = Kind::DnsRecord {
            r#type,
            name: normal(&self.name),
            content: Some(written),
        };
        (kind, fields)
    }

    /// Returns why the record, declared in the zone `zone`, is invalid: its name is not lower
    /// case without a trailing dot and in the zone, `proxied = true` is not of a type Cloudflare
    /// proxies or has a TTL other than 1, or a TTL or a priority is out of the range Cloudflare
    /// takes.
    pub(crate) fn validate(&self, zone: &str) -> Result<(), String> {
        let Record {
            r#type,
            name,
            ttl,
            proxied,
            priority,
            ..
        } = self;
        if *name != name.trim_end_matches('.').to_lowercase() {
            return Err(format!(
                "invalid `name` `{name}`: must be lower case without a trailing dot"
            ));
        }
        let held = punycode(name)
            .map_err(|_| format!("invalid `name` `{name}`: must be valid DNS labels"))?;
        if held != zone && !held.ends_with(&format!(".{zone}")) {
            return Err(format!("invalid `name` `{name}`: must be in zone `{zone}`"));
        }
        if *proxied == Some(true) && !PROXIABLE.contains(r#type) {
            return Err(format!(
                "invalid `proxied` of {} record `{name}`: only A, AAAA and CNAME records are proxied",
                r#type
            ));
        }
        if let (Some(true), Some(ttl)) = (proxied, ttl.filter(|ttl| *ttl != 1)) {
            return Err(format!(
                "invalid `ttl` `{ttl}` of proxied record `{name}`: must be 1, Cloudflare's \
                 automatic"
            ));
        }
        if let Some(ttl) = ttl.filter(|ttl| *ttl != 1 && !TTL.contains(ttl)) {
            return Err(format!(
                "invalid `ttl` `{ttl}` of record `{name}`: must be 1 or 60 to 86400 (30 to 86400 on \
                 an Enterprise zone)"
            ));
        }
        if let Some(priority) = priority.filter(|priority| !PRIORITY.contains(priority)) {
            return Err(format!(
                "invalid `priority` `{priority}` of record `{name}`: must be 0 to 65535"
            ));
        }
        Ok(())
    }
}

impl Zone {
    /// Returns the zone holding the records of `groups`, each by its name.
    pub(crate) fn with(mut self, groups: impl IntoIterator<Item = (String, Group)>) -> Zone {
        self.records
            .extend(groups.into_iter().flat_map(|(name, group)| {
                group
                    .records
                    .into_iter()
                    .map(move |record| (name.clone(), record))
            }));
        self
    }

    /// Returns the refusal of the zone `zone`, declared in `dir`, when a record declares what
    /// [`Record::validate`] refuses, or a name declares two CNAME records.
    pub(crate) fn validate(&self, dir: &str, zone: &str) -> crate::Result<()> {
        let mut cnames = BTreeSet::new();
        self.records
            .iter()
            .try_for_each(|(_, record)| {
                record.validate(zone)?;
                if record.r#type == Type::Cname && !cnames.insert(normal(&record.name)) {
                    return Err(format!("duplicate CNAME record at `{}`", record.name));
                }
                Ok(())
            })
            .map_err(|reason| crate::Error::declared(format!("{dir}/: {reason}")))
    }

    /// Returns the resources the zone declares, each with its declared fields.
    pub(crate) fn resources(&self) -> Vec<(Kind, Fields<Json>)> {
        let records = self.records.iter().map(|(_, record)| record.resource());
        let settings = self.settings.iter().map(|(id, value)| {
            let kind = Kind::Setting { id: id.clone() };
            (kind, Fields::from([(String::from(VALUE), value.clone())]))
        });
        let bot_management = self
            .bot_management
            .iter()
            .map(|declared| (Kind::BotManagement, fields(declared)));
        records.chain(settings).chain(bot_management).collect()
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

/// A DNS record, as Cloudflare holds it, in the members locket reads. A record's `data`, which
/// holds the value of a CAA, SRV or HTTPS record, is not ignored and is named unread.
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

impl http::Answer for CloudflareRecord {
    #[rustfmt::skip]
    const IGNORED: &'static [&'static str] = &[
        "tags", "meta", "settings", "private_routing", "proxiable", "created_on",
        "modified_on", "comment_modified_on", "tags_modified_on", "zone_id", "zone_name",
    ];
}

/// A zone's setting, as Cloudflare holds it, in the members locket reads.
#[derive(Debug, Deserialize)]
struct CloudflareSetting {
    id: String,
    /// The value; a setting that holds none is listed without one.
    value: Option<Json>,
}

impl http::Answer for CloudflareSetting {
    #[rustfmt::skip]
    const IGNORED: &'static [&'static str] = &[
        "editable", "modified_on", "time_remaining", "certificate_status", "validation_errors",
    ];
}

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

/// Returns `name` in Punycode, the form Cloudflare holds a name in, lower case; an error when a
/// label is no valid DNS label.
fn punycode(name: &str) -> Result<String, idna::Errors> {
    idna::domain_to_ascii_cow(name.as_bytes(), idna::AsciiDenyList::EMPTY).map(Cow::into_owned)
}

/// Returns a name as records are compared: in Punycode, lower case, without a trailing dot.
fn normal(name: &str) -> String {
    let name = name.trim_end_matches('.');
    punycode(name).unwrap_or_else(|_| name.to_lowercase())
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

/// The types whose content is a host name: Cloudflare's reference describes a CNAME's as a valid
/// hostname, an MX's as a mail server hostname, an NS's as a name server host name and a PTR's
/// as the domain name pointing to the address.
const HOSTNAME: [&str; 4] = ["CNAME", "MX", "NS", "PTR"];

/// Returns whether a record of `type` holds a host name as its content.
fn hostname(r#type: &str) -> bool {
    HOSTNAME.contains(&r#type)
}

/// Returns a host name as it is compared: as [`normal`] writes a name, the root `.` as itself.
fn host(content: &str) -> String {
    if content == "." {
        String::from(content)
    } else {
        normal(content)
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

/// Returns whether `held` and `declared` are the same content of a record of `type`: host names
/// ignore case and one trailing dot, TXT contents compare as text whatever their quoting and
/// splitting, AAAA addresses compare as addresses, and any other content compares as written.
fn same_content(r#type: &str, held: &str, declared: &str) -> bool {
    match r#type {
        r#type if hostname(r#type) => host(held) == host(declared),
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

/// Sets a proxied record's TTL to automatic: Cloudflare controls a proxied record's TTL.
fn automatic_when_proxied(body: &mut Json) {
    if body["proxied"] == Json::Bool(true) {
        body["ttl"] = Json::from(1);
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
/// kept, then each field `fields` holds that is not null. A null comment leaves out a held mark,
/// so the overwrite clears it, and keeps any other comment.
fn overwrite(current: Json, fields: &Fields<Json>) -> Call<Json> {
    let Json::Object(mut held) = current else {
        return Err(Failure::Unknown(String::from(
            "record read is not an object",
        )));
    };
    held.retain(|field, value| !value.is_null() && !ASSIGNED.contains(&field.as_str()));
    if fields.get(COMMENT).is_some_and(Json::is_null) {
        held.retain(|field, value| field != COMMENT || value.as_str().and_then(marked).is_none());
    }
    let set = fields.iter().filter(|(_, value)| !value.is_null());
    held.extend(set.map(|(field, value)| (field.clone(), value.clone())));
    let mut body = Json::Object(held);
    automatic_when_proxied(&mut body);
    Ok(body)
}

/// Returns the body of bot management's put: `fields`, those that change, alone, as the
/// reference's examples put the fields they change, an object field with the members `held`
/// holds of it under the declared ones.
fn bot_body(held: &Fields<Json>, fields: &Fields<Json>) -> Json {
    let body: Map<String, Json> = fields
        .iter()
        .map(|(field, value)| {
            let value = match (held.get(field), value) {
                (Some(Json::Object(held)), Json::Object(declared)) => {
                    let mut members = held.clone();
                    members.retain(|_, member| !member.is_null());
                    members.extend(declared.clone());
                    Json::Object(members)
                }
                _ => value.clone(),
            };
            (field.clone(), value)
        })
        .collect();
    Json::Object(body)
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

    /// Returns whether the client reads `record`: no comment marks it, or the client's locket
    /// does.
    fn reads(&self, record: &CloudflareRecord) -> bool {
        match record.comment.as_deref().and_then(marked) {
            Some((id, _)) => self.owner.as_deref() == Some(id),
            None => true,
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

    /// Returns `record` as listed: its name in full, and its content, TTL, proxying, priority
    /// and mark, null for a comment that is none, so a record's mark is compared.
    fn record(&self, record: CloudflareRecord) -> Listed {
        let name = qualified(&self.zone, &record.name);
        let content = record.content;
        let mut fields = Fields::from([
            (String::from(CONTENT), Json::from(content.clone())),
            (
                String::from(COMMENT),
                Json::from(record.comment.filter(|comment| marked(comment).is_some())),
            ),
        ]);
        let optional = [
            ("ttl", record.ttl.map(Json::from)),
            (PROXIED, record.proxied.map(Json::from)),
            ("priority", record.priority.map(Json::from)),
        ];
        fields.extend(
            optional
                .into_iter()
                .filter_map(|(field, value)| Some((String::from(field), value?))),
        );
        Listed {
            kind: ResourceKind::Cloudflare(Kind::DnsRecord {
                content: Some(content),
                r#type: record.r#type,
                name,
            }),
            id: record.id,
            fields,
        }
    }

    /// Returns `setting` as listed: its value, when it holds one.
    fn setting(&self, setting: CloudflareSetting) -> Listed {
        Listed {
            id: format!("{}/{}", self.zone, setting.id),
            kind: ResourceKind::Cloudflare(Kind::Setting { id: setting.id }),
            fields: setting
                .value
                .map(|value| (String::from(VALUE), value))
                .into_iter()
                .collect(),
        }
    }

    /// Returns the records of the zone, held as `id`, that the client reads, as listed.
    async fn records(&self, id: &str) -> Call<Listing> {
        let (records, unseen): (Vec<CloudflareRecord>, _) =
            self.list(&format!("zones/{id}/dns_records")).await?;
        let listed = records
            .into_iter()
            .filter(|record| self.reads(record))
            .map(|record| self.record(record))
            .collect();
        Ok(Listing {
            listed,
            unseen,
            ..Listing::default()
        })
    }

    /// Returns the settings of the zone, held as `id`, as listed: its list of them, and each of
    /// `declared` the list leaves out, read by its id; a setting Cloudflare answers absent is not
    /// listed, and one whose read fails otherwise is that setting's failure.
    async fn settings(&self, id: &str, declared: &[&str]) -> Call<Listing> {
        let path = format!("zones/{id}/settings");
        let (settings, _, unseen): (Vec<CloudflareSetting>, _, _) =
            Client::send(self.request(Method::GET, &path)).await?;
        let listed: BTreeSet<String> = settings.iter().map(|setting| setting.id.clone()).collect();
        let mut listing = Listing {
            listed: settings
                .into_iter()
                .map(|setting| self.setting(setting))
                .collect(),
            unseen,
            ..Listing::default()
        };
        for setting in declared
            .iter()
            .filter(|setting| !listed.contains(**setting))
        {
            let path = format!("{path}/{setting}");
            match Client::send(self.request(Method::GET, &path)).await {
                Ok((found, _, unseen)) => listing.extend([Listing {
                    listed: vec![self.setting(found)],
                    unseen,
                    ..Listing::default()
                }]),
                Err(Failure::Absent(_)) => {}
                Err(failure) => listing.failed.push((
                    ResourceKind::Cloudflare(Kind::Setting {
                        id: (*setting).to_owned(),
                    }),
                    failure,
                )),
            }
        }
        Ok(listing)
    }

    /// Returns the bot management of the zone, held as `id`, as listed.
    async fn bot_management(&self, id: &str) -> Call<Listing> {
        let path = format!("zones/{id}/bot_management");
        let (held, _, unseen) = Client::send(self.request(Method::GET, &path)).await?;
        Ok(Listing {
            listed: vec![held_bot_management(id, held)],
            unseen,
            ..Listing::default()
        })
    }
}

/// Returns the bot management of the zone held as `id`, answered as `held`, as listed: each field
/// the zone's plan holds, without those answered null.
fn held_bot_management(id: &str, held: BTreeMap<String, Json>) -> Listed {
    Listed {
        kind: ResourceKind::Cloudflare(Kind::BotManagement),
        id: id.to_owned(),
        fields: held
            .into_iter()
            .filter(|(_, value)| !value.is_null())
            .collect(),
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
mod tests {
    use crate::kind::Kind as _;
    use secrecy::SecretString;
    use serde_json::{Map, Value as Json, json};
    use std::sync::Mutex;
    use wiremock::matchers::{body_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    use super::{
        COMMENT, CONTENT, Call, Client, Failure, Fields, Group, Kind, Listed, Provider as _,
        ResourceKind, ResultInfo, Zone, agrees, mark, marked, same_content, text,
    };
    use crate::fixtures::{answer, given};
    use crate::plan::differences;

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
    fn declared(default: &str, groups: &[&str]) -> Zone {
        let groups = groups.iter().map(|group| {
            (
                String::from("group"),
                toml::from_str(group).expect("a group"),
            )
        });
        toml::from_str::<Zone>(default)
            .expect("a zone")
            .with(groups)
    }

    /// Reads the zone `012.dev` by `client`, with the kinds `default` and the groups declare.
    async fn read(client: &Client, default: &str) -> Call<Vec<Listed>> {
        let kinds: Vec<Kind> = declared(default, &[WEB, MAIL])
            .resources()
            .into_iter()
            .map(|(kind, _)| kind)
            .collect();
        client
            .read(&kinds.iter().collect::<Vec<_>>())
            .await
            .map(|listing| listing.listed)
    }

    /// Returns a held object of the zone at `id`, as an update takes it.
    fn listed(id: impl Into<String>) -> Listed {
        Listed {
            kind: ResourceKind::Cloudflare(Kind::BotManagement),
            id: id.into(),
            fields: Fields::new(),
        }
    }

    fn client(server: &MockServer) -> Client {
        Client::at(
            "012.dev",
            SecretString::from(TOKEN),
            &format!("{}/", server.uri()),
        )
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
            r#type: r#type.into(),
            name: name.into(),
            content: content.map(str::to_owned),
        }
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
        for (found, expected) in [
            (0, "zone `012.dev` not found"),
            (2, "duplicate zone `012.dev`"),
        ] {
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
            let Err(Failure::Refused(message)) = read(&client(&server), DEFAULT).await else {
                panic!("{found} zones read");
            };
            assert!(message.contains(expected), "{message}");
        }
    }

    // The zone's id is looked up by the client's first call and kept for every call after it.
    #[tokio::test]
    async fn a_client_looks_its_zone_up_once_and_a_failed_lookup_again() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/zones"))
            .respond_with(answer(json!([])))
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
        let record = json!({
            "id": "r1", "type": "A", "name": "a.012.dev", "content": "192.0.2.1", "ttl": 1,
            "proxied": false,
        });
        for (verb, route) in [
            ("GET", "/zones/z1/dns_records"),
            ("POST", "/zones/z1/dns_records"),
            ("GET", "/zones/z1/dns_records/r1"),
            ("PUT", "/zones/z1/dns_records/r1"),
            ("DELETE", "/zones/z1/dns_records/r1"),
        ] {
            let result = if route.ends_with("dns_records") && verb == "GET" {
                json!([])
            } else {
                record.clone()
            };
            Mock::given(method(verb))
                .and(path(route))
                .respond_with(answer(result))
                .expect(1)
                .mount(&server)
                .await;
        }
        let client = client(&server);
        let a = kind("A", "a.012.dev", Some("192.0.2.1"));
        let refused = read(&client, "").await;
        assert!(matches!(refused, Err(Failure::Refused(message)) if message.contains("not found")));
        read(&client, "").await.expect("read");
        client.create(&a, &Fields::new()).await.expect("created");
        let update = given(json!({ "ttl": 300 }));
        client
            .update(&a, &listed("r1"), &update)
            .await
            .expect("updated");
        client.delete(&a, "r1").await.expect("deleted");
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
        let held = read(&client(&server), "").await.expect("read");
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
        let held = read(&client(&server), "").await.expect("read");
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

    // A zone's client reads the records no comment marks and those its own locket marks, each
    // with its mark, null for a comment that is none; another locket's records, and every marked
    // record of a client of no locket, are not listed.
    #[tokio::test]
    async fn a_client_reads_unmarked_records_and_its_own_lockets_marked_ones() {
        let server = MockServer::start().await;
        zone(&server).await;
        Mock::given(method("GET"))
            .and(path("/zones/z1/dns_records"))
            .respond_with(page(json!([
                { "id": "1", "type": "A", "name": "a.012.dev", "content": "192.0.2.1",
                  "comment": "written by hand" },
                { "id": "2", "type": "A", "name": "b.012.dev", "content": "192.0.2.2",
                  "comment": "locket own mail" },
                { "id": "3", "type": "A", "name": "c.012.dev", "content": "192.0.2.3",
                  "comment": "locket other mail" },
                { "id": "4", "type": "A", "name": "d.012.dev", "content": "192.0.2.4",
                  "comment": null },
            ])))
            .mount(&server)
            .await;
        let comments = |held: Vec<Listed>| -> Vec<(String, Option<Json>)> {
            held.into_iter()
                .map(|listed| (listed.id, listed.fields.get(COMMENT).cloned()))
                .collect()
        };
        let own = client(&server).owned_by(Some("own"));
        assert_eq!(
            comments(read(&own, "").await.expect("read")),
            [
                (String::from("1"), Some(Json::Null)),
                (String::from("2"), Some(Json::from("locket own mail"))),
                (String::from("4"), Some(Json::Null)),
            ]
        );
        let none = comments(read(&client(&server), "").await.expect("read"));
        let ids: Vec<&str> = none.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["1", "4"]);
        assert_eq!(marked("locket own mail"), Some(("own", "mail")));
        assert_eq!(mark("own", "mail"), "locket own mail");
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
        let held = read(&client(&server), "").await.expect("read");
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

    #[test]
    fn a_host_name_agrees_up_to_case_and_a_trailing_dot_for_each_type_that_holds_one() {
        for held_type in ["CNAME", "MX", "NS", "PTR"] {
            let agree = |held: &str, declared: &str| same_content(held_type, held, declared);
            assert!(
                agree("Aspmx.L.Google.COM.", "aspmx.l.google.com"),
                "{held_type}"
            );
            assert!(
                agree("aspmx.l.google.com", "aspmx.l.google.com."),
                "{held_type}"
            );
            assert!(
                !agree("aspmx.l.google.com", "alt1.aspmx.l.google.com"),
                "{held_type}"
            );
            assert!(agree(".", "."), "{held_type}");
            assert!(!agree(".", "google.com"), "{held_type}");
        }
        assert!(!same_content("TXT", "ABC", "abc"));
        assert!(!same_content("A", "192.0.2.1.", "192.0.2.1"));
    }

    #[test]
    fn a_host_name_is_declared_as_it_is_written_to_cloudflare() {
        let group = r#"
            [[records]]
            type = "MX"
            name = "012.dev"
            content = "ASPMX.L.GOOGLE.COM."
            priority = 1

            [[records]]
            type = "CNAME"
            name = "send.012.dev"
            content = "Target.Example.NET."
        "#;
        let lines: Vec<String> = declared("", &[group])
            .resources()
            .iter()
            .map(|(kind, fields)| {
                format!("{kind} {}", serde_json::to_string(fields).expect("json"))
            })
            .collect();
        assert_eq!(
            lines,
            [
                r#"dns_record/MX/012.dev aspmx.l.google.com {"priority":1}"#,
                r#"dns_record/CNAME/send.012.dev target.example.net {}"#,
            ]
        );
    }

    // A name with Unicode labels is declared as written, and keyed in Punycode, the form
    // Cloudflare holds it in, as is a host name of a record's content.
    #[test]
    fn a_unicode_name_is_declared_as_written_and_keyed_in_punycode() {
        let group = r#"
            [[records]]
            type = "A"
            name = "münchen.012.dev"
            content = "192.0.2.1"

            [[records]]
            type = "MX"
            name = "012.dev"
            content = "mail.münchen.example."
            priority = 1
        "#;
        let zone = declared("", &[group]);
        zone.validate("", "012.dev").expect("valid");
        let lines: Vec<String> = zone
            .resources()
            .iter()
            .map(|(kind, fields)| {
                format!("{kind} {}", serde_json::to_string(fields).expect("json"))
            })
            .collect();
        assert_eq!(
            lines,
            [
                "dns_record/A/xn--mnchen-3ya.012.dev 192.0.2.1 {}",
                r#"dns_record/MX/012.dev mail.xn--mnchen-3ya.example {"priority":1}"#,
            ]
        );
        for name in ["München.012.dev", "münchen.012.dev.", "münchen.example.org"] {
            let group =
                format!("[[records]]\ntype = \"A\"\nname = \"{name}\"\ncontent = \"192.0.2.1\"");
            assert!(
                declared("", &[&group]).validate("", "012.dev").is_err(),
                "{name}"
            );
        }
    }

    // A held name is listed in Punycode, whichever form Cloudflare answers it in, and agrees with
    // its Unicode declaration.
    #[tokio::test]
    async fn a_held_unicode_name_is_listed_in_punycode_and_named_by_its_declaration() {
        let server = MockServer::start().await;
        zone(&server).await;
        Mock::given(method("GET"))
            .and(path("/zones/z1/dns_records"))
            .respond_with(page(json!([
                { "id": "1", "type": "A", "name": "xn--mnchen-3ya.012.dev",
                  "content": "192.0.2.1" },
                { "id": "2", "type": "A", "name": "Bär.012.dev.", "content": "192.0.2.2" },
            ])))
            .mount(&server)
            .await;
        let held = read(&client(&server), "").await.expect("read");
        let kinds: Vec<&Kind> = held
            .iter()
            .filter_map(|listed| match &listed.kind {
                ResourceKind::Cloudflare(kind) => Some(kind),
                _ => None,
            })
            .collect();
        let declared = kind("A", "xn--mnchen-3ya.012.dev", Some("192.0.2.1"));
        assert!(declared.names(kinds[0]));
        assert_eq!(
            kinds[1].to_string(),
            "dns_record/A/xn--br-via.012.dev 192.0.2.2"
        );
    }

    // The plan's create of a record carries its kind's defaults: an automatic TTL, unproxied.
    #[tokio::test]
    async fn a_record_is_created_with_its_kinds_defaults() {
        let server = MockServer::start().await;
        zone(&server).await;
        Mock::given(method("POST"))
            .and(path("/zones/z1/dns_records"))
            .and(body_json(json!({
                "type": "MX", "name": "012.dev", "content": "aspmx.l.google.com", "ttl": 1,
                "proxied": false, "priority": 0,
            })))
            .respond_with(answer(json!({
                "id": "m1", "type": "MX", "name": "012.dev", "content": "aspmx.l.google.com",
            })))
            .expect(1)
            .mount(&server)
            .await;
        let record = kind("MX", "012.dev", Some("aspmx.l.google.com"));
        let mut sent = crate::kind::Kind::defaults(&record);
        sent.extend(given(json!({ "priority": 0 })));
        client(&server)
            .create(&record, &sent)
            .await
            .expect("created");
    }

    #[tokio::test]
    async fn a_proxied_record_takes_ttl_one() {
        let server = MockServer::start().await;
        zone(&server).await;
        Mock::given(method("POST"))
            .and(path("/zones/z1/dns_records"))
            .and(body_json(json!({
                "type": "A", "name": "www.012.dev", "content": "192.0.2.1", "ttl": 1,
                "proxied": true,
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
            .create(&record, &given(json!({ "proxied": true })))
            .await
            .expect("created");
    }

    #[tokio::test]
    async fn an_update_overwrites_the_record_whole_keeping_its_comment_and_tags() {
        let server = MockServer::start().await;
        zone(&server).await;
        let comment = "kept as written";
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
        client(&server)
            .update(
                &kind("A", "cloud.012.dev", Some("192.0.2.1")),
                &listed("r1"),
                &given(json!({ "ttl": 3600 })),
            )
            .await
            .expect("updated");
    }

    // A record a file declares, held with a host's mark, differs in its comment, and its update
    // leaves the mark out of the overwrite, which clears it.
    #[tokio::test]
    async fn a_file_records_held_mark_is_cleared_by_its_update() {
        let (kind, declared) = super::Record {
            r#type: crate::dns::Type::A,
            name: String::from("cloud.012.dev"),
            content: String::from("192.0.2.1"),
            ttl: None,
            proxied: None,
            priority: None,
        }
        .resource();
        let mut declared = declared;
        declared.extend(kind.defaults());
        let server = MockServer::start().await;
        zone(&server).await;
        Mock::given(method("GET"))
            .and(path("/zones/z1/dns_records/r1"))
            .respond_with(answer(json!({
                "id": "r1", "type": "A", "name": "cloud.012.dev", "content": "192.0.2.1",
                "ttl": 1, "proxied": false, "comment": "locket own mail", "tags": [],
            })))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/zones/z1/dns_records/r1"))
            .and(body_json(json!({
                "type": "A", "name": "cloud.012.dev", "content": "192.0.2.1", "ttl": 1,
                "proxied": false, "tags": [],
            })))
            .respond_with(answer(json!({
                "id": "r1", "type": "A", "name": "cloud.012.dev", "content": "192.0.2.1",
                "comment": null,
            })))
            .expect(1)
            .mount(&server)
            .await;
        let updated = client(&server)
            .owned_by(Some("own"))
            .update(&kind, &listed("r1"), &declared)
            .await
            .expect("updated");
        assert_eq!(updated.fields.get(COMMENT), Some(&Json::Null));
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
                "ttl": 300, "proxied": false, "tags": [],
            })))
            .respond_with(answer(json!({
                "id": "r2", "type": "CNAME", "name": "send.012.dev", "content": "target.example.net",
            })))
            .expect(1)
            .mount(&server)
            .await;
        client(&server)
            .update(
                &kind("CNAME", "send.012.dev", None),
                &listed("r2"),
                &given(json!({ "ttl": 300 })),
            )
            .await
            .expect("updated");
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
                &kind("A", "www.012.dev", Some("192.0.2.1")),
                &listed("r3"),
                &given(json!({ "proxied": true })),
            )
            .await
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
        client(&server)
            .delete(&kind("A", "old.012.dev", Some("192.0.2.9")), "r4")
            .await
            .expect("deleted");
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
        assert!(read(&client(&server), "").await.is_ok());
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
            read(&client(&server), DEFAULT).await,
            Err(Failure::Unknown(message)) if message.contains("503")
        ));
    }

    #[tokio::test]
    // A conflict is sent again and a refusal is not; a create answered with a server error is
    // not sent again, as it may have been made.
    async fn a_conflict_retries_and_a_refusal_does_not() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/zones"))
            .respond_with(failure(403, 9109, "Invalid access token"))
            .expect(1)
            .mount(&server)
            .await;
        let Err(Failure::Refused(message)) = read(&client(&server), DEFAULT).await else {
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
        assert!(read(&client(&server), DEFAULT).await.is_err());

        let server = MockServer::start().await;
        zone(&server).await;
        Mock::given(method("POST"))
            .and(path("/zones/z1/dns_records"))
            .respond_with(failure(500, 1, "no").insert_header("retry-after", "0"))
            .expect(1)
            .mount(&server)
            .await;
        let created = client(&server)
            .create(&kind("A", "a.012.dev", Some("192.0.2.1")), &Fields::new())
            .await;
        assert!(matches!(created, Err(Failure::Unknown(_))), "{created:?}");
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
            let kind = Kind::Setting { id: id.into() };
            client(&server)
                .update(
                    &kind,
                    &listed(format!("012.dev/{id}")),
                    &given(json!({ "value": value })),
                )
                .await
                .expect("patched");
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
            id: "prefetch_preload".into(),
        };
        let failed = client(&server)
            .update(
                &kind,
                &listed("012.dev/prefetch_preload"),
                &given(json!({ "value": "on" })),
            )
            .await;
        assert_eq!(
            failed,
            Err(Failure::Refused(String::from(
                "403: 1015: You do not have permission to change this setting"
            )))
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
        let held = read(&client(&server), DEFAULT).await.expect("read");
        let value = |id: &str| {
            held.iter()
                .find(|listed| listed.id == format!("012.dev/{id}"))
                .expect("listed")
                .fields["value"]
                .clone()
        };
        let setting = |id: &str| Kind::Setting { id: id.into() };
        let agrees =
            |id: &str, declared: Json| setting(id).agrees("value", Some(&value(id)), &declared);
        assert_eq!(value("browser_cache_ttl"), json!(30.0));
        assert!(agrees("browser_cache_ttl", json!(30)));
        assert!(agrees("ciphers", json!(["ECDHE-ECDSA-AES128-GCM-SHA256"])));
        assert!(!agrees("ssl", json!("strict")));
    }

    // The members of a record and a setting that locket knows and does not read are no surprise;
    // `data`, which holds the value of a CAA record, is named.
    #[tokio::test]
    async fn only_the_members_locket_does_not_know_are_unseen() {
        let server = MockServer::start().await;
        zone(&server).await;
        Mock::given(method("GET"))
            .and(path("/zones/z1/dns_records"))
            .respond_with(page(json!([{
                "id": "1", "type": "CAA", "name": "012.dev",
                "content": "0 issue \"letsencrypt.org\"", "ttl": 1, "proxied": false,
                "proxiable": false, "comment": null, "tags": [], "meta": { "auto_added": false },
                "settings": {}, "private_routing": false, "zone_id": "z1", "zone_name": "012.dev",
                "created_on": "2026-01-01T00:00:00Z", "modified_on": "2026-01-02T00:00:00Z",
                "comment_modified_on": null, "tags_modified_on": null,
                "data": { "flags": 0, "tag": "issue", "value": "letsencrypt.org" },
            }])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/zones/z1/settings"))
            .respond_with(answer(json!([{
                "id": "ssl", "value": "full", "editable": true,
                "modified_on": "2026-01-02T00:00:00Z", "time_remaining": 0,
            }])))
            .mount(&server)
            .await;
        let kinds: Vec<Kind> = declared("settings = { ssl = \"strict\" }", &[])
            .resources()
            .into_iter()
            .map(|(kind, _)| kind)
            .collect();
        let listing = client(&server)
            .read(&kinds.iter().collect::<Vec<_>>())
            .await
            .expect("read");
        let unseen: Vec<&str> = listing.unseen.iter().map(String::as_str).collect();
        assert_eq!(unseen, ["result[].data"]);
    }

    // A declared setting the zone's list leaves out is read by its id; one Cloudflare answers
    // absent is not listed, and one that holds no value is listed without it. Another failure of
    // a single read is that setting's failure, and the rest of the zone is read.
    #[tokio::test]
    async fn a_setting_the_list_leaves_out_is_read_by_its_id() {
        let default = r#"
            [settings]
            ssl = "strict"
            min_tls_version = "1.2"
            no_such_setting = "on"
            odd = "on"
        "#;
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
                { "id": "odd", "editable": true },
            ])))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/zones/z1/settings/min_tls_version"))
            .respond_with(answer(json!({ "id": "min_tls_version", "value": "1.2" })))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/zones/z1/settings/no_such_setting"))
            .respond_with(failure(404, 1007, "no such setting"))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        let client = client(&server);
        let held = read(&client, default).await.expect("read");
        let by_id = |id: &str| {
            held.iter()
                .find(|listed| listed.id == format!("012.dev/{id}"))
        };
        assert_eq!(
            by_id("min_tls_version").expect("read alone").fields["value"],
            "1.2"
        );
        assert_eq!(by_id("ssl").expect("listed").fields["value"], "full");
        assert!(by_id("odd").expect("listed bare").fields.is_empty());
        assert!(by_id("no_such_setting").is_none());

        Mock::given(method("GET"))
            .and(path("/zones/z1/settings/no_such_setting"))
            .respond_with(failure(403, 9109, "no access"))
            .expect(1)
            .mount(&server)
            .await;
        let kinds: Vec<Kind> = declared(default, &[WEB, MAIL])
            .resources()
            .into_iter()
            .map(|(kind, _)| kind)
            .collect();
        let listing = client
            .read(&kinds.iter().collect::<Vec<_>>())
            .await
            .expect("the rest of the zone");
        assert!(
            listing
                .listed
                .iter()
                .any(|listed| listed.id == "012.dev/ssl")
        );
        assert_eq!(
            listing.failed,
            [(
                ResourceKind::Cloudflare(Kind::Setting {
                    id: String::from("no_such_setting")
                }),
                Failure::Refused(String::from("403: 9109: no access"))
            )]
        );
    }

    // Bot management is put with the fields it is given alone; a field answered null is not held.
    #[tokio::test]
    async fn bot_management_puts_the_given_fields_and_holds_no_null_field() {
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
        let held = read(&client, DEFAULT).await.expect("read");
        let bot = held
            .iter()
            .find(|listed| matches!(listed.kind, ResourceKind::Cloudflare(Kind::BotManagement)))
            .expect("bot management");
        assert_eq!(bot.id, "z1");
        assert!(!bot.fields.contains_key("sbfm_likely_automated"));
        let kind = Kind::BotManagement;
        let agrees =
            |field: &str, declared: Json| kind.agrees(field, bot.fields.get(field), &declared);
        assert!(agrees("ai_agents", json!({ "openai_agent": "block" })));
        assert!(!agrees("fight_mode", json!(true)));
        client
            .update(&kind, bot, &given(json!({ "fight_mode": true })))
            .await
            .expect("put");
    }

    /// Bot management as a zone holds it: a put sets each field it carries, an object field to the
    /// object it carries, and is answered with the whole configuration.
    struct Bot(Mutex<Map<String, Json>>);

    impl Respond for Bot {
        fn respond(&self, request: &Request) -> ResponseTemplate {
            let Ok(Json::Object(put)) = request.body_json::<Json>() else {
                return failure(400, 1, "a put carries an object");
            };
            let mut held = self.0.lock().expect("the configuration");
            held.extend(put);
            answer(Json::Object(held.clone()))
        }
    }

    // A field the declaration leaves out keeps its value across an update, and so do the members
    // of an object field it declares in part.
    #[tokio::test]
    async fn a_bot_management_setting_left_undeclared_survives_an_update() {
        let held = json!({
            "fight_mode": false, "enable_js": true, "suppress_session_score": true,
            "ai_agents": { "openai_agent": "disabled", "muse": "block" },
            "using_latest_model": true,
        });
        let held: Map<String, Json> = serde_json::from_value(held).expect("a configuration");
        let server = MockServer::start().await;
        zone(&server).await;
        Mock::given(method("PUT"))
            .and(path("/zones/z1/bot_management"))
            .respond_with(Bot(Mutex::new(held.clone())))
            .expect(1)
            .mount(&server)
            .await;
        let before = Listed {
            kind: ResourceKind::Cloudflare(Kind::BotManagement),
            id: String::from("z1"),
            fields: held.into_iter().collect(),
        };
        let declared = given(json!({
            "fight_mode": true, "ai_agents": { "openai_agent": "block" },
        }));
        let updated = client(&server)
            .update(&Kind::BotManagement, &before, &declared)
            .await
            .expect("put");
        let puts: Vec<Json> = server
            .received_requests()
            .await
            .expect("requests")
            .iter()
            .filter(|request| request.method.as_str() == "PUT")
            .map(|request| request.body_json().expect("a JSON body"))
            .collect();
        assert_eq!(
            puts,
            [json!({
                "fight_mode": true, "ai_agents": { "openai_agent": "block", "muse": "block" },
            })]
        );
        assert_eq!(updated.fields["fight_mode"], true);
        assert_eq!(updated.fields["enable_js"], true);
        assert_eq!(updated.fields["suppress_session_score"], true);
        assert_eq!(
            updated.fields["ai_agents"],
            json!({ "openai_agent": "block", "muse": "block" })
        );
    }

    // The per-category AI controls are declared, read, compared and put: the declared fields
    // alone, `ai_agents` with its held agents under the declared one; the answer holds the
    // configuration after the put.
    #[tokio::test]
    async fn bot_managements_ai_controls_are_read_compared_and_put() {
        let default = r#"
            [bot-management]
            ai_training = "block"
            ai_search = "block"
            ai_user = "disabled"
            ai_agents = { openai_agent = "block" }
            content_bots_protection = "block"
            crawler_protection = "enabled"
            is_robots_txt_managed = true
        "#;
        let held = json!({
            "enable_js": false, "fight_mode": false, "ai_bots_protection": "disabled",
            "content_bots_protection": "disabled", "crawler_protection": "disabled",
            "ai_training": "disallow", "ai_search": "disabled", "ai_user": "only_on_ad_pages",
            "ai_agents": { "anthropic_agent": "disabled", "openai_agent": "disabled" },
            "is_robots_txt_managed": false, "cf_robots_variant": "policy_only",
            "ai_bots_migration_opt_out": false, "using_latest_model": true,
            "stale_zone_configuration": { "sbfm_likely_automated": "allow" },
        });
        let put = json!({
            "content_bots_protection": "block", "crawler_protection": "enabled",
            "ai_training": "block", "ai_search": "block", "ai_user": "disabled",
            "ai_agents": { "anthropic_agent": "disabled", "openai_agent": "block" },
            "is_robots_txt_managed": true,
        });
        let after = json!({
            "enable_js": false, "fight_mode": false, "ai_bots_protection": "disabled",
            "content_bots_protection": "block", "crawler_protection": "enabled",
            "ai_training": "block", "ai_search": "block", "ai_user": "disabled",
            "ai_agents": { "anthropic_agent": "disabled", "openai_agent": "block" },
            "is_robots_txt_managed": true, "cf_robots_variant": "policy_only",
            "ai_bots_migration_opt_out": false, "using_latest_model": true,
        });
        let server = MockServer::start().await;
        zone(&server).await;
        Mock::given(method("GET"))
            .and(path("/zones/z1/dns_records"))
            .respond_with(answer(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/zones/z1/bot_management"))
            .respond_with(answer(held))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/zones/z1/bot_management"))
            .and(body_json(put))
            .respond_with(answer(after))
            .expect(1)
            .mount(&server)
            .await;
        let client = client(&server);
        let zone = declared(default, &[]);
        let [(kind, declared)] = zone.resources().try_into().expect("bot management alone");
        let listed = read(&client, default).await.expect("read");
        let bot = listed
            .iter()
            .find(|listed| matches!(listed.kind, ResourceKind::Cloudflare(Kind::BotManagement)))
            .expect("bot management");
        let resource = ResourceKind::Cloudflare(kind.clone());
        let differing: Vec<String> = differences(&resource, &bot.fields, &declared)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            differing,
            [
                "ai_agents: {\"anthropic_agent\":\"disabled\",\"openai_agent\":\"disabled\"} -> \
                 {\"openai_agent\":\"block\"}",
                "ai_search: disabled -> block",
                "ai_training: disallow -> block",
                "ai_user: only_on_ad_pages -> disabled",
                "content_bots_protection: disabled -> block",
                "crawler_protection: disabled -> enabled",
                "is_robots_txt_managed: false -> true",
            ]
        );
        let updated = client.update(&kind, bot, &declared).await.expect("put");
        assert!(differences(&resource, &updated.fields, &declared).is_empty());
    }

    // A bot management field takes only the values Cloudflare's reference lists, an agent only
    // those it names, and no field it does not name writable; each refusal names what it takes.
    #[test]
    fn a_bot_management_value_cloudflare_does_not_list_is_refused() {
        for (text, expected) in [
            (
                r#"bot-management = { ai_training = "allow" }"#,
                "expected one of `disabled`, `disallow`, `block`, `only_on_ad_pages`",
            ),
            (
                r#"bot-management = { ai_agents = { someone_agent = "block" } }"#,
                "expected one of `anthropic_agent`, `google_agent`, `instinct`, `muse`, \
                 `openai_agent`",
            ),
            (
                r#"bot-management = { crawler_protection = "block" }"#,
                "expected `enabled` or `disabled`",
            ),
            (
                "bot-management = { using_latest_model = true }",
                "unknown field `using_latest_model`",
            ),
        ] {
            let refused = toml::from_str::<Zone>(text).expect_err(text).to_string();
            assert!(refused.contains(expected), "{refused}");
        }
    }

    #[test]
    fn a_key_without_content_names_any_content() {
        let record = |content: Option<&str>| kind("A", "cloud.012.dev", content);
        assert!(record(None).names(&record(Some("203.0.113.7"))));
        assert!(record(Some("203.0.113.7")).names(&record(Some("203.0.113.7"))));
        assert!(!record(Some("203.0.113.8")).names(&record(Some("203.0.113.7"))));
        assert!(!record(Some("203.0.113.7")).names(&record(None)));
    }

    // A record is declared keyed by its content; the plan keys a record alone at its type and
    // name by its discriminator's removal, its content then a field.
    #[test]
    fn a_record_is_declared_keyed_by_its_content() {
        let zone = declared(DEFAULT, &[WEB, MAIL]);
        zone.validate("", "012.dev").expect("valid");
        let lines: Vec<String> = zone
            .resources()
            .iter()
            .map(|(kind, fields)| {
                format!("{kind} {}", serde_json::to_string(fields).expect("json"))
            })
            .collect();
        assert_eq!(
            lines,
            [
                r#"dns_record/CNAME/send.012.dev target.example.net {}"#,
                r#"dns_record/AAAA/v6.012.dev 2001:db8::1 {}"#,
                r#"dns_record/TXT/012.dev v=spf1 include:_spf.example.net -all {}"#,
                r#"dns_record/MX/012.dev aspmx.l.google.com {"priority":0}"#,
                r#"setting/browser_cache_ttl {"value":30}"#,
                r#"setting/ciphers {"value":["ECDHE-ECDSA-AES128-GCM-SHA256"]}"#,
                r#"setting/ssl {"value":"strict"}"#,
                r#"bot_management {"ai_agents":{"openai_agent":"block"},"fight_mode":true,"sbfm_likely_automated":"allow"}"#,
            ]
        );
        let (key, field, value) = kind("TXT", "_dmarc.012.dev", Some("v=DMARC1; p=none"))
            .discriminator()
            .expect("a record's content discriminates it");
        assert_eq!(key, kind("TXT", "_dmarc.012.dev", None));
        assert_eq!(
            (field.as_str(), value),
            (CONTENT, json!("v=DMARC1; p=none"))
        );
        assert!(Kind::BotManagement.discriminator().is_none());
    }

    #[test]
    fn a_name_declares_one_cname() {
        let cname = |content: &str| {
            format!(
                "[[records]]\ntype = \"CNAME\"\nname = \"send.012.dev\"\ncontent = \"{content}\"\n"
            )
        };
        let one = cname("a.example.net");
        declared("", &[&one])
            .validate("", "012.dev")
            .expect("one CNAME");
        let two = format!("{one}{}", cname("b.example.net"));
        let refused = declared("", &[&two])
            .validate("", "012.dev")
            .expect_err("two CNAMEs")
            .to_string();
        assert!(
            refused.contains("duplicate CNAME record at `send.012.dev`"),
            "{refused}"
        );
    }

    // A record declares what Cloudflare's API accepts: `proxied` of an A, AAAA or CNAME, a TTL of
    // 1 or 30 to 86400, a priority of 0 to 65535; each refusal names the values it takes.
    #[test]
    fn a_record_the_api_always_refuses_is_refused_naming_what_it_takes() {
        let record = |fields: &str| {
            let group = format!(
                "[[records]]\nname = \"mail.012.dev\"\ncontent = \"203.0.113.7\"\n{fields}"
            );
            declared("", &[&group]).validate("", "012.dev")
        };
        for (fields, expected) in [
            (
                "type = \"MX\"\nproxied = true",
                "invalid `proxied` of MX record `mail.012.dev`",
            ),
            (
                "type = \"TXT\"\nproxied = true",
                "invalid `proxied` of TXT record `mail.012.dev`",
            ),
            (
                "type = \"A\"\nproxied = true\nttl = 300",
                "invalid `ttl` `300` of proxied record `mail.012.dev`: must be 1",
            ),
            (
                "type = \"A\"\nttl = 0",
                "invalid `ttl` `0` of record `mail.012.dev`: must be 1 or 60 to 86400",
            ),
            (
                "type = \"A\"\nttl = 20",
                "invalid `ttl` `20` of record `mail.012.dev`",
            ),
            ("type = \"A\"\nttl = 86401", "invalid `ttl` `86401`"),
            (
                "type = \"MX\"\npriority = 65536",
                "invalid `priority` `65536` of record `mail.012.dev`: must be 0 to 65535",
            ),
            ("type = \"MX\"\npriority = -1", "invalid `priority` `-1`"),
        ] {
            let refused = record(fields).expect_err(fields).to_string();
            assert!(refused.contains(expected), "{refused}");
        }
        for fields in [
            "type = \"A\"\nproxied = true",
            "type = \"A\"\nproxied = true\nttl = 1",
            "type = \"AAAA\"\nproxied = true",
            "type = \"CNAME\"\nproxied = true",
            "type = \"MX\"\nproxied = false",
            "type = \"A\"\nttl = 1",
            "type = \"A\"\nttl = 30",
            "type = \"A\"\nttl = 86400",
            "type = \"MX\"\npriority = 0",
            "type = \"MX\"\npriority = 65535",
        ] {
            record(fields).expect(fields);
        }
    }

    #[test]
    fn a_record_outside_its_zone_or_in_upper_case_is_refused() {
        for name in ["mail.example.org", "Mail.012.dev", "mail.012.dev."] {
            let group =
                format!("[[records]]\ntype = \"A\"\nname = \"{name}\"\ncontent = \"203.0.113.7\"");
            assert!(
                declared("", &[&group]).validate("", "012.dev").is_err(),
                "{name}"
            );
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
