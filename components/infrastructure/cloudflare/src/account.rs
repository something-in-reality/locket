//! A zone's settings, `accounts.cloudflare.<zone>`: the zone's own settings and its bot
//! management, the things they declare, and the request body for a change to the bot management.
//!
//! ```nix
//! accounts.cloudflare."example.org" = {
//!   settings = { ssl = "strict"; always_use_https = "on"; };
//!   bot-management = { fight_mode = false; ai_training = "block"; };
//! };
//! ```
//!
//! A setting is the thing `setting <id>` ([`Kind::Setting`]), keyed by Cloudflare's id. Its state
//! is the value configured, in Cloudflare's JSON. The bot management is the thing
//! `bot-management <zone>` ([`Kind::BotManagement`]). Its
//! state is the fields configured, limited to those Cloudflare's reference documents as writable,
//! each with the values the reference lists ([`BotManagement`]). Both exist as long as the zone
//! does: neither is created or deleted, and one that is not configured is neither read nor
//! changed.

use std::collections::BTreeMap;
use std::fmt;

use infrastructure::account::{Thing, changed};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The kind of a thing a zone's settings configure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A setting of the zone, named by Cloudflare's id.
    Setting,
    /// The zone's bot management, named by the zone.
    BotManagement,
}

impl fmt::Display for Kind {
    /// Writes the kind as a plan shows it: `setting` or `bot-management`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Kind::Setting => "setting",
            Kind::BotManagement => "bot-management",
        })
    }
}

/// A zone's settings.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Settings {
    /// The value of each setting, keyed by Cloudflare's id.
    #[serde(default)]
    settings: BTreeMap<String, Value>,
    /// The bot management fields, or `None` if none are configured.
    bot_management: Option<BotManagement>,
}

impl Settings {
    /// Returns the things the settings declare for the zone `zone`: each setting, then the bot
    /// management.
    pub(crate) fn configured(&self, zone: &str) -> Vec<Thing<Kind>> {
        let settings = self.settings.iter().map(|(id, value)| Thing {
            kind: Kind::Setting,
            name: id.clone(),
            state: value.clone(),
        });
        let bot = self.bot_management.as_ref().map(|fields| Thing {
            kind: Kind::BotManagement,
            name: zone.to_owned(),
            state: serde_json::to_value(fields).expect("the bot management's fields serialize"),
        });
        settings.chain(bot).collect()
    }
}

/// `bot-management`: the fields of a zone's bot management that Cloudflare's reference documents
/// as writable, with the reference's names and values. An omitted field keeps its current value.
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
    /// Whether Bot Management switches to each new detection model automatically.
    #[serde(skip_serializing_if = "Option::is_none")]
    auto_update_model: Option<bool>,
    /// Bot Management's cookie on end-user devices.
    #[serde(skip_serializing_if = "Option::is_none")]
    bm_cookie_enabled: Option<bool>,
    /// Whether Bot Management's session score tracking is suppressed.
    #[serde(skip_serializing_if = "Option::is_none")]
    suppress_session_score: Option<bool>,
}

/// `ai_agents`: the action on each personal AI agent that Cloudflare lists. An omitted agent
/// keeps its current action.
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

/// Returns the bot management `existing`, as stored by Cloudflare, without its null fields.
pub(crate) fn bot_management(existing: Value) -> Value {
    match existing {
        Value::Object(mut fields) => {
            fields.retain(|_, value| !value.is_null());
            Value::Object(fields)
        }
        existing => existing,
    }
}

/// Returns the fields to send for a change of the bot management from `from` to `to`, both as
/// the settings configure them, to a zone whose current bot management is `existing`. The result
/// contains each field that changes. For an object field, it contains the members of `existing`
/// overlaid with the members configured in `to`.
pub(crate) fn put(existing: &Value, from: &Value, to: &Value) -> Value {
    let fields = changed(from, to).into_iter().map(|(field, value)| {
        let value = match (existing.get(&field), value) {
            (Some(Value::Object(existing)), Value::Object(configured)) => {
                let mut members = existing.clone();
                members.retain(|_, member| !member.is_null());
                members.extend(configured);
                Value::Object(members)
            }
            (_, value) => value,
        };
        (field, value)
    });
    Value::Object(fields.collect())
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use infrastructure::InvalidSettings;
    use serde_json::json;

    use super::{Settings, put};

    #[test]
    fn settings_with_a_field_or_value_the_reference_does_not_list_are_refused() {
        let refused = [
            r#"{ "settings": {}, "bots": {} }"#,
            r#"{ "bot-management": { "fight_mode": true, "ai_scrapers": "block" } }"#,
            r#"{ "bot-management": { "ai_training": "allow" } }"#,
        ];
        for settings in refused {
            let parsed = infrastructure::settings::<Settings>("zone `example.org`", settings);
            assert_matches!(parsed, Err(InvalidSettings { .. }));
        }
    }

    #[test]
    fn a_bot_management_change_sends_each_changed_field_over_the_zones_members() {
        let existing = json!({
            "fight_mode": false,
            "ai_agents": { "muse": "block", "instinct": null, "openai_agent": "disabled" },
        });
        let from = json!({ "fight_mode": false, "ai_agents": { "muse": "block" } });
        let to = json!({ "fight_mode": false, "ai_agents": { "openai_agent": "block" } });
        let fields = json!({ "ai_agents": { "muse": "block", "openai_agent": "block" } });
        assert_eq!(put(&existing, &from, &to), fields);
    }
}
