//! A zone's file, `accounts/cloudflare/<zone>.toml`: its settings and its bot management, the
//! things they state, and the body of a change of the bot management.
//!
//! ```toml
//! settings = { ssl = "strict", always_use_https = "on" }
//! bot-management = { fight_mode = false, ai_training = "block" }
//! ```
//!
//! A setting is the thing `setting <id>`, its state the value the file states, by Cloudflare's
//! id and in its JSON. The bot management is the thing `bot-management <zone>`, its state the
//! fields the file states, of those Cloudflare's reference names writable, each with the values
//! it lists ([`BotManagement`]). Each exists with its zone: neither is made or deleted, and one
//! the file does not state is neither read nor changed.

use std::collections::BTreeMap;
use std::str::FromStr;

use locket::schema::provider::account::Resource;
use locket::schema::{Error, Result};
use provider::account::resource;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The kind of a zone's setting.
pub(crate) const SETTING: &str = "setting";

/// The kind of a zone's bot management.
pub(crate) const BOT_MANAGEMENT: &str = "bot-management";

/// A zone's file.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct File {
    /// The settings, by Cloudflare's id, each its value.
    #[serde(default)]
    settings: BTreeMap<String, Value>,
    /// The bot management's fields; none where the file states none.
    bot_management: Option<BotManagement>,
}

impl FromStr for File {
    type Err = Error;

    /// Parses a zone's file.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] naming what the grammar refuses.
    fn from_str(text: &str) -> Result<File> {
        toml::from_str(text).map_err(|error| Error::Reject(format!("invalid zone file: {error}")))
    }
}

impl File {
    /// Returns the things the file states of the zone `zone`: each setting, then the bot
    /// management.
    pub(crate) fn stated(&self, zone: &str) -> Vec<Resource> {
        let settings = self
            .settings
            .iter()
            .map(|(id, value)| resource(SETTING, id, value));
        let bot = self.bot_management.as_ref().map(|fields| {
            let fields =
                serde_json::to_value(fields).expect("the bot management's fields serialize");
            resource(BOT_MANAGEMENT, zone, &fields)
        });
        settings.chain(bot).collect()
    }
}

/// `bot-management`: the fields of a zone's bot management Cloudflare's reference names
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

/// `ai_agents`: the action on each personal AI agent Cloudflare names. An agent left out is kept
/// as held.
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

/// The action on AI bots of `ai_bots_protection`, `ai_search`, `ai_user` and each of
/// `ai_agents`.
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

/// Returns the bot management Cloudflare holds as `held`, without the fields it holds null.
pub(crate) fn bot_management(held: Value) -> Value {
    match held {
        Value::Object(mut fields) => {
            fields.retain(|_, value| !value.is_null());
            Value::Object(fields)
        }
        held => held,
    }
}

/// Returns the fields a change of the bot management from `from` to `to`, as the file states
/// each, puts to a zone whose bot management holds `held`: each field that changes, and of an
/// object, the members `to` states laid over those `held` holds.
pub(crate) fn put(held: &Value, from: &Value, to: &Value) -> Value {
    let Value::Object(to) = to else {
        return to.clone();
    };
    let changed = to
        .iter()
        .filter(|(field, value)| from.get(*field) != Some(*value));
    let fields = changed.map(|(field, value)| {
        let value = match (held.get(field), value) {
            (Some(Value::Object(held)), Value::Object(stated)) => {
                let mut members = held.clone();
                members.retain(|_, member| !member.is_null());
                members.extend(stated.clone());
                Value::Object(members)
            }
            _ => value.clone(),
        };
        (field.clone(), value)
    });
    Value::Object(fields.collect())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    // A zone's file states its settings and its bot management, each a thing; a field the
    // grammar does not know, or a value Cloudflare does not list, is refused.
    #[test]
    fn a_zone_s_file_states_its_settings_and_bot_management() {
        let file: File = r#"
            settings = { ssl = "strict", minify = { css = "on" } }
            bot-management = { fight_mode = false, ai_training = "block", crawler_protection = "enabled" }
        "#
        .parse()
        .expect("a zone's file");
        let stated = file.stated("example.org");
        let bot =
            json!({ "fight_mode": false, "ai_training": "block", "crawler_protection": "enabled" });
        assert_eq!(
            stated,
            [
                resource(SETTING, "minify", &json!({ "css": "on" })),
                resource(SETTING, "ssl", &json!("strict")),
                resource(BOT_MANAGEMENT, "example.org", &bot),
            ]
        );
        for refused in [
            "records = {}",
            "bot-management = { fight = true }",
            "bot-management = { ai_training = \"maybe\" }",
        ] {
            assert!(
                matches!(refused.parse::<File>(), Err(Error::Reject(_))),
                "{refused}"
            );
        }
        let empty = "".parse::<File>().map(|file| file.stated("example.org"));
        assert_eq!(empty, Ok(Vec::new()));
    }

    // A change puts the fields that change alone; an object field the members stated over those
    // held.
    #[test]
    fn a_change_of_the_bot_management_puts_the_fields_that_change() {
        let held = json!({ "fight_mode": true, "ai_agents": { "muse": "block", "instinct": "block" }, "enable_js": true });
        let from = json!({ "fight_mode": true, "ai_agents": { "muse": "block" } });
        let to = json!({ "fight_mode": true, "ai_agents": { "muse": "disabled" } });
        assert_eq!(
            put(&held, &from, &to),
            json!({ "ai_agents": { "muse": "disabled", "instinct": "block" } })
        );
        assert_eq!(
            bot_management(json!({ "fight_mode": false, "using_latest_model": null })),
            json!({ "fight_mode": false })
        );
    }
}
