# An owner of GitHub, `accounts.github.<login>`, a user or an organization: the organization's
# settings and members, and the repositories. A table that is null is neither read nor changed.
{ lib, ... }:
let
  inherit (lib) mkOption types;
in
{
  options = {
    organization = mkOption {
      type = types.nullOr (types.attrsOf types.anything);
      default = null;
      example.blog = "example.org";
      description = "The organization's settings, by GitHub's names.";
    };

    members = mkOption {
      type = types.nullOr (
        types.attrsOf (
          types.submodule {
            options.role = mkOption {
              type = types.enum [
                "admin"
                "member"
              ];
              description = "The user's role in the organization.";
            };
          }
        )
      );
      default = null;
      example.alice.role = "admin";
      description = "The organization's members by login; a member not configured is removed.";
    };

    repository = mkOption {
      type = types.attrsOf types.anything;
      default = { };
      example.visibility = "private";
      description = "The settings every repository shares, by GitHub's names.";
    };

    repositories = mkOption {
      type = types.nullOr (types.attrsOf (types.attrsOf types.anything));
      default = null;
      example.site.description = "The site";
      description = "The repositories by name, each with its own settings over the shared ones; a repository not configured is deleted.";
    };
  };
}
