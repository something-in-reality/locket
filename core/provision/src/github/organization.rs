//! An organization's settings: their declaration, the answer GitHub reads them in, and how a
//! held setting is read.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};

use super::{Client, Reply, or_default, read};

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
pub(crate) struct OrganizationAnswer {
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
}

impl Client {
    /// Sets `settings` of the owner's organization, and returns GitHub's answer.
    pub(super) async fn set_organization(
        &self,
        settings: &Map<String, Json>,
    ) -> Reply<OrganizationAnswer> {
        let route = format!("orgs/{}", self.login);
        let answer = self.patch(&route, &Json::Object(settings.clone())).await?;
        read(answer)
    }
}
