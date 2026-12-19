# A zone of Cloudflare, `accounts.cloudflare.<zone>`, which contains the records of the hostnames
# below its name: its settings and its bot management.
{ lib, ... }:
let
  inherit (lib) mkOption types;

  # A field of the bot management, null to keep Cloudflare's value.
  field =
    type: description:
    mkOption {
      type = types.nullOr type;
      default = null;
      inherit description;
    };

  # The action on AI bots.
  action = types.enum [
    "disabled"
    "block"
    "only_on_ad_pages"
  ];

  # Super Bot Fight Mode's action on automated requests.
  sbfm = types.enum [
    "allow"
    "block"
    "managed_challenge"
  ];
in
{
  options = {
    settings = mkOption {
      type = types.attrsOf types.anything;
      default = { };
      example = {
        ssl = "strict";
        always_use_https = "on";
      };
      description = "The value of each of the zone's settings, by Cloudflare's id; a setting not configured is neither read nor changed.";
    };

    bot-management = mkOption {
      type = types.nullOr (
        types.submodule {
          options = {
            fight_mode = field types.bool "Bot Fight Mode.";
            enable_js = field types.bool "JavaScript detections.";
            jsd_api_results_enabled = field types.bool "JavaScript detection results submitted through the API.";
            ai_bots_protection = field action "The managed rule against AI scrapers and crawlers.";
            ai_training = field (types.enum [
              "disabled"
              "disallow"
              "block"
              "only_on_ad_pages"
            ]) "The robots.txt policy for AI model training bots.";
            ai_search = field action "The robots.txt policy for AI search bots.";
            ai_user = field action "The robots.txt policy for AI assistant and agent bots.";
            ai_agents = field (types.submodule {
              options = lib.genAttrs [
                "anthropic_agent"
                "google_agent"
                "instinct"
                "muse"
                "openai_agent"
              ] (agent: field action "The action on `${agent}`.");
            }) "The action on each personal AI agent Cloudflare lists.";
            content_bots_protection = field (types.enum [
              "block"
              "disabled"
            ]) "The rule against content bots with low bot scores.";
            crawler_protection = field (types.enum [
              "enabled"
              "disabled"
            ]) "The link maze for AI scrapers and crawlers.";
            is_robots_txt_managed = field types.bool "The robots.txt Cloudflare manages, prepended to the zone's own.";
            bot_preference_sync_enabled = field types.bool "Bot Preference Sync: robots.txt served from the AI search, user and training settings.";
            cf_robots_variant = field (types.enum [
              "off"
              "policy_only"
            ]) "The Robots Access Control License variant.";
            ai_bots_migration_opt_out = field types.bool "The zone's opt-out of AI bots managed-rule updates.";
            optimize_wordpress = field types.bool "Super Bot Fight Mode's protections tuned for WordPress.";
            sbfm_definitely_automated = field sbfm "Super Bot Fight Mode's action on definitely automated requests.";
            sbfm_likely_automated = field sbfm "Super Bot Fight Mode's action on likely automated requests.";
            sbfm_static_resource_protection = field types.bool "Super Bot Fight Mode's static resource protection.";
            sbfm_verified_bots = field (types.enum [
              "allow"
              "block"
            ]) "Super Bot Fight Mode's action on verified bots.";
            auto_update_model = field types.bool "Whether Bot Management switches to each new detection model automatically.";
            bm_cookie_enabled = field types.bool "Bot Management's cookie on end-user devices.";
            suppress_session_score = field types.bool "Whether Bot Management's session score tracking is suppressed.";
          };
        }
      );
      default = null;
      example = {
        fight_mode = false;
        ai_training = "block";
      };
      description = "The fields of the zone's bot management that Cloudflare documents as writable, by Cloudflare's names, each null to keep Cloudflare's value; null to neither read nor change it.";
    };
  };
}
