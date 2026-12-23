# A zone of Cloudflare, `accounts.cloudflare.<zone>`, which holds the records of the names that end
# with its own: its settings and its bot management, by Cloudflare's names. What is not configured is
# neither read nor changed.
{ lib, ... }:
let
  fields =
    example: description:
    lib.mkOption {
      type = lib.types.attrsOf lib.types.anything;
      default = { };
      inherit example description;
    };
in
{
  options = {
    settings = fields {
      ssl = "strict";
      always_use_https = "on";
    } "The value of each of the zone's settings, by its id.";

    bot-management = fields {
      fight_mode = false;
      ai_training = "disallow";
    } "The fields of the zone's bot management.";
  };
}
