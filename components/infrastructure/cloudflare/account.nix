# A zone of Cloudflare, `accounts.cloudflare.<zone>`, which holds the records of the hostnames
# below its name: its settings and its bot management.
{ lib, ... }:
let
  inherit (lib) mkOption types;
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
      type = types.nullOr (types.attrsOf types.anything);
      default = null;
      example = {
        fight_mode = false;
        ai_training = "block";
      };
      description = "The fields of the zone's bot management that Cloudflare documents as writable, by Cloudflare's names; null to neither read nor change it.";
    };
  };
}
