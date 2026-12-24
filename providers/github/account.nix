# An owner of GitHub, `accounts.github.<login>`, a user or an organization: the organization's settings
# and members, and the repositories, by GitHub's names. A member or a repository that was never configured
# is neither read nor changed, and a field that is not configured keeps GitHub's value.
{ config, lib, ... }:
let
  inherit (lib)
    mapAttrs'
    mkOption
    nameValuePair
    types
    ;

  fields = types.attrsOf types.anything;

  # A table of resources, each by its fields.
  table =
    example: description:
    mkOption {
      type = types.attrsOf fields;
      default = { };
      inherit example description;
    };
in
{
  options = {
    organization = mkOption {
      type = fields;
      default = { };
      example.blog = "example.org";
      description = "The organization's settings.";
    };

    members =
      table { user.role = "admin"; }
        "The organization's members, by login, each with its `role`, `admin` or `member`. One that was configured, and is no longer, is removed.";

    repository = mkOption {
      type = fields;
      default = { };
      example.visibility = "private";
      description = "The fields that every repository has unless it has its own.";
    };

    repositories =
      table { site.description = "The site"; }
        "The repositories, by name, each with its own fields. One that was configured, and is no longer, is deleted by a deploy that names it (`locket deploy --losing`); `archived = true` keeps it, read-only.";
  };

  config.resources =
    lib.optionalAttrs (config.organization != { }) { inherit (config) organization; }
    // mapAttrs' (login: nameValuePair "member ${login}") config.members
    // mapAttrs' (
      name: own: nameValuePair "repository ${name}" ({ archived = false; } // config.repository // own)
    ) config.repositories;
}
