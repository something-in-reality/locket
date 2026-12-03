//! An organization's settings: their declaration, the answer GitHub reads them in, and how a
//! held setting is read.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};

use crate::http::Answer;
use crate::kind::{Exists, Info};
use crate::plan::{Listed, fields};
use crate::resource::Kind as ResourceKind;

use super::{Client, Kind, Reply, or_default, read};

/// What the plan knows of the organization: it exists with its owner.
pub(super) const INFO: Info = Info {
    exists: Exists::WithParent,
    ..Info::new(super::step(crate::forge::Step::Organization))
};

/// The fields of an organization locket sets: GitHub's names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Organization {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    billing_email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    blog: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_organization_projects: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_repository_projects: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    members_can_create_repositories: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    members_can_create_public_repositories: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    members_can_create_private_repositories: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    members_can_create_internal_repositories: Option<bool>,
}

/// An organization as GitHub answers it, in the members locket reads.
#[derive(Debug, Deserialize)]
pub(super) struct OrganizationAnswer {
    pub(super) id: u64,
    #[serde(default, deserialize_with = "or_default")]
    name: String,
    #[serde(default, deserialize_with = "or_default")]
    billing_email: String,
    #[serde(default, deserialize_with = "or_default")]
    blog: String,
    #[serde(default, deserialize_with = "or_default")]
    description: String,
    #[serde(default, deserialize_with = "or_default")]
    has_organization_projects: bool,
    #[serde(default, deserialize_with = "or_default")]
    has_repository_projects: bool,
    #[serde(default, deserialize_with = "or_default")]
    members_can_create_repositories: bool,
    #[serde(default, deserialize_with = "or_default")]
    members_can_create_public_repositories: bool,
    #[serde(default, deserialize_with = "or_default")]
    members_can_create_private_repositories: bool,
    #[serde(default, deserialize_with = "or_default")]
    members_can_create_internal_repositories: bool,
    #[serde(default)]
    plan: Json,
}

impl OrganizationAnswer {
    /// Returns whether the organization is on an enterprise plan.
    pub(super) fn is_enterprise(&self) -> bool {
        self.plan["name"].as_str() == Some("enterprise")
    }

    /// Returns the organization's settings as GitHub holds them: a string or flag held as `null`
    /// is `""` or `false`. The internal-repositories flag exists on an enterprise plan only, and
    /// off it is not held.
    pub(super) fn state(&self) -> Organization {
        Organization {
            name: Some(self.name.clone()),
            billing_email: Some(self.billing_email.clone()),
            blog: Some(self.blog.clone()),
            description: Some(self.description.clone()),
            has_organization_projects: Some(self.has_organization_projects),
            has_repository_projects: Some(self.has_repository_projects),
            members_can_create_repositories: Some(self.members_can_create_repositories),
            members_can_create_public_repositories: Some(
                self.members_can_create_public_repositories,
            ),
            members_can_create_private_repositories: Some(
                self.members_can_create_private_repositories,
            ),
            members_can_create_internal_repositories: self
                .is_enterprise()
                .then_some(self.members_can_create_internal_repositories),
        }
    }

    /// Returns the organization as listed, held as `id`.
    pub(super) fn listed(&self, id: String) -> Listed {
        Listed {
            kind: ResourceKind::Forge(Kind::Organization),
            id,
            fields: fields(&self.state()),
        }
    }
}

impl Answer for OrganizationAnswer {
    #[rustfmt::skip]
    const IGNORED: &'static [&'static str] = &[
        // Identity and state GitHub derives.
        "login", "node_id", "url", "html_url", "avatar_url", "repos_url", "events_url",
        "hooks_url", "issues_url", "members_url", "public_members_url", "type", "is_verified",
        "created_at", "updated_at", "archived_at",
        // Counts.
        "public_repos", "public_gists", "followers", "following", "total_private_repos",
        "owned_private_repos", "private_gists", "disk_usage", "collaborators",
        // Profile fields locket does not manage.
        "company", "location", "email", "twitter_username",
        // Settings locket does not manage.
        "default_repository_permission", "default_repository_branch",
        "two_factor_requirement_enabled", "members_allowed_repository_creation_type",
        "members_can_create_pages", "members_can_create_public_pages",
        "members_can_create_private_pages", "members_can_delete_repositories",
        "members_can_change_repo_visibility", "members_can_invite_outside_collaborators",
        "members_can_delete_issues", "display_commenter_full_name_setting_enabled",
        "readers_can_create_discussions", "members_can_create_teams",
        "members_can_view_dependency_insights", "members_can_fork_private_repositories",
        "web_commit_signoff_required", "deploy_keys_enabled_for_repositories",
        "secret_scanning_push_protection_custom_link",
        "secret_scanning_push_protection_custom_link_enabled",
        "secret_scanning_validity_checks_enabled",
        // Code security defaults for new repositories, which GitHub replaced with code security
        // configurations.
        "advanced_security_enabled_for_new_repositories",
        "dependabot_alerts_enabled_for_new_repositories",
        "dependabot_security_updates_enabled_for_new_repositories",
        "dependency_graph_enabled_for_new_repositories",
        "secret_scanning_enabled_for_new_repositories",
        "secret_scanning_push_protection_enabled_for_new_repositories",
    ];
}

impl Client {
    /// Sets `settings` of the owner's organization, and returns GitHub's answer.
    pub(super) async fn set_organization(
        &self,
        settings: &Map<String, Json>,
    ) -> Reply<OrganizationAnswer> {
        let route = format!("orgs/{}", self.login);
        let answer = self.patch(&route, &Json::Object(settings.clone())).await?;
        Ok(read(answer)?.0)
    }
}
