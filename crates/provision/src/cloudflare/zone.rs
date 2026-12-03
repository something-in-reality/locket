//! A zone's file, `<zone>.toml`, and its settings and bot management: their declaration, how a
//! held value is compared, and the client's calls on them.

use std::collections::{BTreeMap, BTreeSet};

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};

use crate::http::{self, Call, Failure};
use crate::plan::{Fields, Listed, Listing, fields};
use crate::resource::Kind as ResourceKind;

use super::{Client, Kind};

/// The field a setting holds its value in.
pub(super) const VALUE: &str = "value";

/// `<zone>.toml`: the zone's settings and bot management. Its records are stated by what uses
/// each name, so `[[records]]` is refused.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Zone {
    /// Whether the file states `[[records]]`, which [`Zone::validate`] refuses.
    #[serde(default, deserialize_with = "stated")]
    records: bool,
    /// The settings, by Cloudflare's id, each with its value.
    #[serde(default)]
    pub(crate) settings: BTreeMap<String, Json>,
    /// The bot management's fields.
    pub(crate) bot_management: Option<BotManagement>,
}

/// Reads any value as stated.
pub(super) fn stated<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    serde::de::IgnoredAny::deserialize(deserializer).map(|_| true)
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

impl Zone {
    /// Returns the refusal of the zone's file `path` when it states `[[records]]`.
    pub(crate) fn validate(&self, path: &str) -> crate::Result<()> {
        if self.records {
            return Err(crate::Error::Records {
                path: std::path::PathBuf::from(path),
            });
        }
        Ok(())
    }

    /// Returns the resources the zone declares, each with its declared fields.
    pub(crate) fn resources(&self) -> Vec<(Kind, Fields<Json>)> {
        let settings = self.settings.iter().map(|(id, value)| {
            let kind = Kind::Setting { id: id.clone() };
            (kind, Fields::from([(String::from(VALUE), value.clone())]))
        });
        let bot_management = self
            .bot_management
            .iter()
            .map(|declared| (Kind::BotManagement, fields(declared)));
        settings.chain(bot_management).collect()
    }
}

/// A zone's setting, as Cloudflare holds it, in the members locket reads.
#[derive(Debug, Deserialize)]
pub(super) struct CloudflareSetting {
    pub(super) id: String,
    /// The value; a setting that holds none is listed without one.
    pub(super) value: Option<Json>,
}

impl http::Answer for CloudflareSetting {
    #[rustfmt::skip]
    const IGNORED: &'static [&'static str] = &[
        "editable", "modified_on", "time_remaining", "certificate_status", "validation_errors",
    ];
}

/// Returns whether a held value agrees with a declared one: numbers by value, arrays by element,
/// an object when it holds every field declared of it (a declared null is a field held null or
/// not at all), and any other value by equality.
pub(super) fn agrees(held: &Json, declared: &Json) -> bool {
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

/// Returns the body of bot management's put: `fields`, those that change, alone, as the
/// reference's examples put the fields they change, an object field with the members `held`
/// holds of it under the declared ones.
pub(super) fn bot_body(held: &Fields<Json>, fields: &Fields<Json>) -> Json {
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

/// Returns the bot management of the zone held as `id`, answered as `held`, as listed: each field
/// the zone's plan holds, without those answered null.
pub(super) fn held_bot_management(id: &str, held: BTreeMap<String, Json>) -> Listed {
    Listed {
        kind: ResourceKind::Cloudflare(Kind::BotManagement),
        id: id.to_owned(),
        fields: held
            .into_iter()
            .filter(|(_, value)| !value.is_null())
            .collect(),
    }
}

impl Client {
    /// Returns `setting` as listed: its value, when it holds one.
    pub(super) fn setting(&self, setting: CloudflareSetting) -> Listed {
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

    /// Reads the settings of the zone, held as `id`: its list of them, and each of `declared` the
    /// list leaves out, read by its id; a setting Cloudflare answers absent is not read, and one
    /// whose read fails otherwise is that setting's failure.
    pub(super) async fn read_settings(&self, id: &str, declared: &[&str]) -> Call<SettingsRead> {
        let path = format!("zones/{id}/settings");
        let (settings, _, unseen): (Vec<CloudflareSetting>, _, _) =
            Client::send(self.request(Method::GET, &path)).await?;
        let listed: BTreeSet<String> = settings.iter().map(|setting| setting.id.clone()).collect();
        let mut read = SettingsRead {
            found: settings,
            failed: Vec::new(),
            unseen,
        };
        for setting in declared
            .iter()
            .filter(|setting| !listed.contains(**setting))
        {
            let path = format!("{path}/{setting}");
            match Client::send(self.request(Method::GET, &path)).await {
                Ok((found, _, unseen)) => {
                    read.found.push(found);
                    read.unseen.extend(unseen);
                }
                Err(Failure::Absent(_)) => {}
                Err(failure) => read.failed.push(((*setting).to_owned(), failure)),
            }
        }
        Ok(read)
    }

    /// Returns the settings of the zone, held as `id`, as listed.
    pub(super) async fn settings(&self, id: &str, declared: &[&str]) -> Call<Listing> {
        let read = self.read_settings(id, declared).await?;
        Ok(Listing {
            listed: read
                .found
                .into_iter()
                .map(|setting| self.setting(setting))
                .collect(),
            failed: read
                .failed
                .into_iter()
                .map(|(setting, failure)| {
                    (
                        ResourceKind::Cloudflare(Kind::Setting { id: setting }),
                        failure,
                    )
                })
                .collect(),
            unseen: read.unseen,
            ..Listing::default()
        })
    }

    /// Reads the bot management of the zone, held as `id`.
    pub(super) async fn read_bot_management(
        &self,
        id: &str,
    ) -> Call<(BTreeMap<String, Json>, http::Unseen)> {
        let path = format!("zones/{id}/bot_management");
        let (held, _, unseen) = Client::send(self.request(Method::GET, &path)).await?;
        Ok((held, unseen))
    }

    /// Returns the bot management of the zone, held as `id`, as listed.
    pub(super) async fn bot_management(&self, id: &str) -> Call<Listing> {
        let (held, unseen) = self.read_bot_management(id).await?;
        Ok(Listing {
            listed: vec![held_bot_management(id, held)],
            unseen,
            ..Listing::default()
        })
    }
}

/// What a read of a zone's settings found.
pub(super) struct SettingsRead {
    /// The settings read.
    pub(super) found: Vec<CloudflareSetting>,
    /// The settings whose read failed, with why.
    pub(super) failed: Vec<(String, Failure)>,
    /// The paths of the members locket does not read.
    pub(super) unseen: http::Unseen,
}
