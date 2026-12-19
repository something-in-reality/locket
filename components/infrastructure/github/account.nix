# An owner of GitHub, `accounts.github.<login>`, a user or an organization: the organization's
# settings and members, and the repositories, by GitHub's names. A table that is null is neither
# read nor changed, and a field that is null keeps GitHub's value.
{ lib, ... }:
let
  inherit (lib) mkOption types;

  # A field of GitHub's, null to keep GitHub's value.
  field =
    type: description:
    mkOption {
      type = types.nullOr type;
      default = null;
      inherit description;
    };

  # The fields of a repository that locket sets; `own`, whether they are a repository's own,
  # which alone may archive it.
  repository =
    own:
    types.submodule {
      options = {
        description = field types.str "The repository's description.";
        visibility =
          field
            (types.enum [
              "public"
              "private"
              "internal"
            ])
            "Who can see the repository: everyone, the owner and its collaborators, or the enterprise's members.";
        has_issues = field types.bool "Whether the repository has issues.";
        has_projects = field types.bool "Whether the repository has projects.";
        has_wiki = field types.bool "Whether the repository has a wiki.";
      }
      // lib.optionalAttrs own {
        archived = field types.bool "Whether the repository is archived; null unarchives it.";
      };
    };
in
{
  options = {
    organization = mkOption {
      type = types.nullOr (
        types.submodule {
          options = {
            name = field types.str "The organization's display name.";
            billing_email = field types.str "The organization's billing email address.";
            blog = field types.str "The organization's website.";
            description = field types.str "The organization's description.";
            has_organization_projects = field types.bool "Whether the organization has projects.";
            has_repository_projects = field types.bool "Whether the organization's repositories have projects.";
            members_can_create_repositories = field types.bool "Whether members can create repositories.";
            members_can_create_public_repositories = field types.bool "Whether members can create public repositories.";
            members_can_create_private_repositories = field types.bool "Whether members can create private repositories.";
            members_can_create_internal_repositories = field types.bool "Whether members can create internal repositories.";
          };
        }
      );
      default = null;
      example.blog = "example.org";
      description = "The organization's settings.";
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
      type = repository false;
      default = { };
      example.visibility = "private";
      description = "The settings every repository shares.";
    };

    repositories = mkOption {
      type = types.nullOr (types.attrsOf (repository true));
      default = null;
      example.site.description = "The site";
      description = "The repositories by name, each with its own settings over the shared ones; a repository not configured is deleted.";
    };
  };
}
