//! An owner's settings, `accounts.github.<login>`, the things they declare, and the plan.
//!
//! ```nix
//! accounts.github.example = {
//!   organization.blog = "012.dev";
//!   members.alice.role = "admin";
//!   repository.visibility = "private";         # the settings every repository shares
//!   repositories.website.description = "012.dev";  # a repository's own, over the shared ones
//!   repositories.old.archived = true;          # a repository's own settings alone archive it
//! };
//! ```
//!
//! The state of each thing is the fields the settings configure for it, with GitHub's field
//! names. A field the settings omit keeps GitHub's value.
//!
//! | Resource | Name | If the settings declare the table but not the thing |
//! |---|---|---|
//! | `organization` | the owner's login | exists with the owner: never created or deleted |
//! | `member` | the user's login | deleted |
//! | `repository` | the repository's name | deleted |
//!
//! A table the settings omit is neither read nor changed. Logins and repository names are
//! compared case-insensitively. A repository is archived if its own settings set
//! `archived = true`, and unarchived if they set `archived = false` or omit the field. An
//! archived repository is read-only, so a repository the settings declare archived is compared by
//! its `archived` field only.

use std::collections::BTreeMap;
use std::str::FromStr;

use infrastructure::account::{read, resource, state};
use locket::schema::provider::Resource;
use locket::schema::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The kind of an owner's organization.
pub(crate) const ORGANIZATION: &str = "organization";

/// The kind of a user's membership of the organization.
pub(crate) const MEMBER: &str = "member";

/// The kind of a repository.
pub(crate) const REPOSITORY: &str = "repository";

/// The field of a repository that archives it.
pub(crate) const ARCHIVED: &str = "archived";

/// The field of a repository that specifies who can see it.
pub(crate) const VISIBILITY: &str = "visibility";

/// An owner's settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    /// The organization's settings.
    organization: Option<Organization>,
    /// The organization's members, by login.
    members: Option<BTreeMap<String, Member>>,
    /// The settings every repository shares.
    #[serde(default)]
    repository: Repository,
    /// The repositories, by name.
    repositories: Option<BTreeMap<String, Repository>>,
}

impl FromStr for Settings {
    type Err = Error;

    /// Parses an owner's settings.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] naming the part of the settings that is malformed.
    fn from_str(text: &str) -> Result<Settings> {
        let settings: Settings = serde_json::from_str(text)
            .map_err(|error| Error::Reject(format!("invalid owner settings: {error}")))?;
        if settings.repository.archived.is_some() {
            return Err(Error::Reject(
                "invalid owner settings: `archived` is configured in a repository's own settings, \
                 `repositories.<name>`"
                    .to_owned(),
            ));
        }
        Ok(settings)
    }
}

/// The tables an owner's settings declare in full. An entry missing from such a table does not
/// belong to the locket.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Tables {
    /// Whether the settings declare the organization's members.
    pub(crate) members: bool,
    /// Whether the settings declare the owner's repositories.
    pub(crate) repositories: bool,
}

impl Settings {
    /// Returns the things the settings declare for the owner `login`: its organization, each member,
    /// and each repository with its own settings overriding the shared ones.
    pub(crate) fn stated(&self, login: &str) -> Vec<Resource> {
        let organization = (self.organization.iter())
            .map(|organization| resource(ORGANIZATION, login, &fields(organization)));
        let members = (self.members.iter().flatten())
            .map(|(user, member)| resource(MEMBER, user, &fields(member)));
        let repositories = (self.repositories.iter().flatten()).map(|(name, own)| {
            let settings = own.over(&self.repository);
            resource(REPOSITORY, name, &fields(&settings))
        });
        organization.chain(members).chain(repositories).collect()
    }

    /// Returns the tables the settings declare.
    pub(crate) fn tables(&self) -> Tables {
        Tables {
            members: self.members.is_some(),
            repositories: self.repositories.is_some(),
        }
    }

    /// Returns whether the settings configure anything that only an organization has.
    pub(crate) fn is_organization(&self) -> bool {
        self.organization.is_some() || self.members.is_some()
    }
}

/// Returns the fields of a thing, as the settings configure them, as the JSON of its state.
fn fields<T: Serialize>(fields: &T) -> Value {
    serde_json::to_value(fields).expect("a thing's fields serialize")
}

/// `[organization]`: the fields of an organization that locket sets, with GitHub's names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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

/// A user's role in an organization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Role {
    /// A member.
    Member,
    /// An owner of the organization.
    Admin,
}

impl Role {
    /// Returns GitHub's name for the role: `member` or `admin`.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Role::Member => "member",
            Role::Admin => "admin",
        }
    }
}

/// `[members.<user>]`: a membership.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Member {
    /// The user's role.
    pub(crate) role: Role,
}

/// Who can see a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Visibility {
    /// Everyone.
    Public,
    /// The owner and its collaborators.
    Private,
    /// The enterprise's members.
    Internal,
}

/// The fields of a repository that locket sets, with GitHub's names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Repository {
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    visibility: Option<Visibility>,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_issues: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_projects: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_wiki: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    archived: Option<bool>,
}

impl Repository {
    /// Returns these settings overlaid on `shared`: each field set here, otherwise the field from
    /// `shared`. `archived` is taken from these settings only, and is `false` if not set.
    fn over(&self, shared: &Repository) -> Repository {
        Repository {
            description: self
                .description
                .clone()
                .or_else(|| shared.description.clone()),
            visibility: self.visibility.or(shared.visibility),
            has_issues: self.has_issues.or(shared.has_issues),
            has_projects: self.has_projects.or(shared.has_projects),
            has_wiki: self.has_wiki.or(shared.has_wiki),
            archived: Some(self.archived.unwrap_or(false)),
        }
    }
}

/// The owner's current contents of the tables its settings declare.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Held {
    /// The organization's settings, if they are configured.
    pub(crate) organization: Option<Value>,
    /// Each member and its role, if the settings declare the members.
    pub(crate) members: Vec<(String, Role)>,
    /// Each repository and its settings, if the settings declare the repositories.
    pub(crate) repositories: Vec<(String, Value)>,
}

/// Returns whether `stated` lists the thing of `kind` named `name`, ignoring case.
fn listed(stated: &[Resource], kind: &str, name: &str) -> bool {
    stated
        .iter()
        .any(|thing| thing.kind == kind && thing.name.eq_ignore_ascii_case(name))
}

/// Returns whether `value` marks its repository as archived.
fn archived(value: &Value) -> bool {
    value[ARCHIVED] == json!(true)
}

/// Returns the things that currently exist for an owner whose current contents are `held`, given
/// `stated`, the things its settings declare, and `tables`, the tables they declare. The result
/// contains each declared thing that exists, under the name the settings use, and each member or
/// repository missing from a declared table.
pub(crate) fn holds(stated: &[Resource], tables: Tables, held: &Held) -> Vec<Resource> {
    let mut holds = Vec::new();
    for thing in stated {
        let value = match thing.kind.as_str() {
            ORGANIZATION => held.organization.clone(),
            MEMBER => (held.members.iter())
                .find(|(user, _)| user.eq_ignore_ascii_case(&thing.name))
                .map(|(_, role)| json!({ "role": role })),
            _ => (held.repositories.iter())
                .find(|(name, _)| name.eq_ignore_ascii_case(&thing.name))
                .map(|(_, held)| held.clone()),
        };
        if let Some(value) = value {
            holds.push(resource(&thing.kind, &thing.name, &value));
        }
    }
    if tables.members {
        let unlisted = (held.members.iter())
            .filter(|(user, _)| !listed(stated, MEMBER, user))
            .map(|(user, role)| resource(MEMBER, user, &json!({ "role": role })));
        holds.extend(unlisted);
    }
    if tables.repositories {
        let unlisted = (held.repositories.iter())
            .filter(|(name, _)| !listed(stated, REPOSITORY, name))
            .map(|(name, held)| resource(REPOSITORY, name, held));
        holds.extend(unlisted);
    }
    holds
}

/// Returns `held` as read through `stated`, the thing the settings declare under the same name.
/// A repository that is archived and that the settings declare archived is compared by its
/// `archived` field only, so `stated` is returned. Any other thing is read by the fields the
/// settings configure
/// ([`read`]).
pub(crate) fn as_stated(held: &Resource, stated: &Resource) -> Resource {
    let stated_archived = |thing: &Resource| state(thing).is_ok_and(|value| archived(&value));
    if held.kind == REPOSITORY && stated_archived(held) && stated_archived(stated) {
        return stated.clone();
    }
    read(held, stated)
}
