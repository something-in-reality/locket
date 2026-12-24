# An owner of GitHub, `accounts.github.<login>`, a user or an organization: the organization's settings
# and members, and the repositories, by GitHub's names. A repository that was never configured is not changed,
# and a field that is not configured keeps GitHub's value.
{ config, lib, ... }:
let
  inherit (lib)
    mapAttrs'
    mkOption
    nameValuePair
    types
    ;

  fields = types.attrsOf types.anything;

in
{
  options = {
    organization = mkOption {
      type = fields;
      default = { };
      example.blog = "example.org";
      description = "The organization's settings.";
    };

    members = mkOption {
      type = types.attrsOf (
        types.submodule {
          options.role = mkOption {
            type = types.enum [
              "admin"
              "member"
            ];
            description = "Whether the member owns the organization.";
          };
        }
      );
      default = { };
      example.user.role = "admin";
      description = "All the organization's members, by login. Where any is configured, each other member and invitation is removed by a deploy that names it (`locket deploy --losing members`).";
    };

    repository = mkOption {
      type = fields;
      default = { };
      example.visibility = "private";
      description = "The fields that every repository has unless it has its own.";
    };

    repositories = mkOption {
      type = types.attrsOf fields;
      default = { };
      example.site.description = "The site";
      description = "The repositories, by name, each with its own fields. One that does not exist is created. Each has the locket's mark in its variable `LOCKET`, which only its collaborators can read; one that was made by hand gets it. One that is no longer configured is deleted by a deploy that names it (`locket deploy --losing`); `archived = true` keeps it, read-only.";
    };
  };

  config.resources =
    lib.optionalAttrs (config.organization != { }) { inherit (config) organization; }
    // lib.optionalAttrs (config.members != { }) {
      members = lib.mapAttrs (_: member: member.role) config.members;
    }
    // mapAttrs' (
      name: own: nameValuePair "repository ${name}" ({ archived = false; } // config.repository // own)
    ) config.repositories;
}
