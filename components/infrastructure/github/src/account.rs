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
use std::fmt;

use infrastructure::account::Thing;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::error::{Error, Result};

/// The kind of a thing an owner's settings configure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The owner's organization, named by the owner's login.
    Organization,
    /// A user's membership of the organization, named by the user's login.
    Member,
    /// A repository, named by its name.
    Repository,
}

impl fmt::Display for Kind {
    /// Writes the kind as a plan shows it: `organization`, `member` or `repository`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Kind::Organization => "organization",
            Kind::Member => "member",
            Kind::Repository => "repository",
        })
    }
}

/// The field of a repository that archives it.
const ARCHIVED: &str = "archived";

/// The field of a repository that specifies who can see it.
const VISIBILITY: &str = "visibility";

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

impl Settings {
    /// Parses the settings of the owner `login`.
    ///
    /// # Errors
    ///
    /// [`Error::Infrastructure`] if they do not parse, and [`Error::SharedArchived`] if the settings
    /// every repository shares configure `archived`.
    pub(crate) fn parse(login: &str, text: &str) -> Result<Settings> {
        let settings: Settings = infrastructure::settings(&format!("owner `{login}`"), text)?;
        if settings.repository.archived.is_some() {
            return Err(Error::SharedArchived(login.to_owned()));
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
    pub(crate) fn configured(&self, login: &str) -> Vec<Thing<Kind>> {
        let organization = (self.organization.iter())
            .map(|organization| thing(Kind::Organization, login, fields(organization)));
        let members = (self.members.iter().flatten())
            .map(|(user, member)| thing(Kind::Member, user, fields(member)));
        let repositories = (self.repositories.iter().flatten()).map(|(name, own)| {
            let settings = own.over(&self.repository);
            thing(Kind::Repository, name, fields(&settings))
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

/// Returns the thing of `kind` named `name` with the state `state`.
fn thing(kind: Kind, name: &str, state: Value) -> Thing<Kind> {
    Thing {
        kind,
        name: name.to_owned(),
        state,
    }
}

/// `organization`: the fields of an organization that locket sets, with GitHub's names.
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

/// `members.<user>`: a membership.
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
pub(crate) struct Contents {
    /// The organization's settings, if they are configured.
    pub(crate) organization: Option<Value>,
    /// Each member and its role, if the settings declare the members.
    pub(crate) members: Vec<(String, Role)>,
    /// Each repository and its settings, if the settings declare the repositories.
    pub(crate) repositories: Vec<(String, Value)>,
}

/// Returns whether `configured` lists the thing of `kind` named `name`, ignoring case.
fn listed(configured: &[Thing<Kind>], kind: Kind, name: &str) -> bool {
    configured
        .iter()
        .any(|thing| thing.kind == kind && thing.name.eq_ignore_ascii_case(name))
}

/// Returns whether `value` marks its repository as archived.
fn archived(value: &Value) -> bool {
    value[ARCHIVED] == json!(true)
}

/// Returns the things that currently exist for an owner whose current contents are `contents`,
/// given `configured`, the things its settings declare, and `tables`, the tables they declare. The
/// result contains each declared thing that exists, under the name the settings use, and each
/// member or repository missing from a declared table.
pub(crate) fn existing(
    configured: &[Thing<Kind>],
    tables: Tables,
    contents: &Contents,
) -> Vec<Thing<Kind>> {
    let member = |role: &Role| json!({ "role": role });
    let mut existing = Vec::new();
    for configured in configured {
        let named = |name: &String| name.eq_ignore_ascii_case(&configured.name);
        let state = match configured.kind {
            Kind::Organization => contents.organization.clone(),
            Kind::Member => (contents.members.iter())
                .find(|(user, _)| named(user))
                .map(|(_, role)| member(role)),
            Kind::Repository => (contents.repositories.iter())
                .find(|(name, _)| named(name))
                .map(|(_, value)| value.clone()),
        };
        if let Some(state) = state {
            existing.push(thing(configured.kind, &configured.name, state));
        }
    }
    if tables.members {
        let unlisted = (contents.members.iter())
            .filter(|(user, _)| !listed(configured, Kind::Member, user))
            .map(|(user, role)| thing(Kind::Member, user, member(role)));
        existing.extend(unlisted);
    }
    if tables.repositories {
        let unlisted = (contents.repositories.iter())
            .filter(|(name, _)| !listed(configured, Kind::Repository, name))
            .map(|(name, value)| thing(Kind::Repository, name, value.clone()));
        existing.extend(unlisted);
    }
    existing
}

/// Returns `existing` as read through `configured`, the thing the settings declare under the same
/// name. A repository that is archived and that the settings declare archived is compared by its
/// `archived` field only, so `configured` is returned. Any other thing is read by the fields the
/// settings configure ([`Thing::as_configured`]).
pub(crate) fn as_configured(existing: &Thing<Kind>, configured: &Thing<Kind>) -> Thing<Kind> {
    let repository = existing.kind == Kind::Repository;
    if repository && archived(&existing.state) && archived(&configured.state) {
        return configured.clone();
    }
    existing.as_configured(configured)
}

/// A request that sets fields of a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Edit {
    /// Sets these fields with the repository's own route.
    Fields(Map<String, Value>),
    /// Sets the repository's visibility, which GitHub answers as unprocessable where the
    /// repository already has it.
    Visibility(Value),
}

/// Returns the requests that set `fields` of a repository, in the order GitHub requires: an
/// unarchive, the other fields, the visibility, and finally an archive. An archived repository
/// takes no other change.
pub(crate) fn edits(mut fields: Map<String, Value>) -> Vec<Edit> {
    let archived = fields.remove(ARCHIVED);
    let visibility = fields.remove(VISIBILITY);
    let archive =
        |archived: bool| Edit::Fields(Map::from_iter([(ARCHIVED.to_owned(), json!(archived))]));
    let mut edits = Vec::new();
    if archived == Some(Value::Bool(false)) {
        edits.push(archive(false));
    }
    if !fields.is_empty() {
        edits.push(Edit::Fields(fields));
    }
    edits.extend(visibility.map(Edit::Visibility));
    if archived == Some(Value::Bool(true)) {
        edits.push(archive(true));
    }
    edits
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use serde_json::{Value, json};

    use super::{
        Contents, Edit, Kind, Role, Settings, Tables, as_configured, edits, existing, thing,
    };
    use crate::error::Error;

    /// Returns the settings of the owner `acme` from `json`.
    fn settings(json: &Value) -> Result<Settings, Error> {
        Settings::parse("acme", &json.to_string())
    }

    #[test]
    fn settings_with_an_unknown_field_are_invalid() {
        let parsed = settings(&json!({ "teams": {} }));
        assert_matches!(
            parsed,
            Err(Error::Infrastructure(
                infrastructure::Error::Settings { .. }
            ))
        );
    }

    #[test]
    fn the_shared_repository_settings_cannot_archive() {
        let parsed = settings(&json!({ "repository": { "archived": true } }));
        assert_matches!(parsed, Err(Error::SharedArchived(login)) if login == "acme");
    }

    #[test]
    fn a_repositorys_own_settings_override_the_shared_ones_and_alone_archive_it() {
        let parsed = settings(&json!({
            "repository": { "visibility": "private", "has_wiki": false },
            "repositories": { "site": { "visibility": "public" } },
        }));
        let configured = parsed.expect("valid settings").configured("acme");
        let fields = json!({ "visibility": "public", "has_wiki": false, "archived": false });
        assert_eq!(configured, [thing(Kind::Repository, "site", fields)]);
    }

    #[test]
    fn a_member_or_repository_missing_from_a_declared_table_is_listed_as_existing() {
        let configured = [thing(Kind::Member, "alice", json!({ "role": "admin" }))];
        let tables = Tables {
            members: true,
            repositories: false,
        };
        let contents = Contents {
            organization: None,
            members: vec![
                ("Alice".to_owned(), Role::Admin),
                ("bob".to_owned(), Role::Member),
            ],
            repositories: vec![("site".to_owned(), json!({ "archived": false }))],
        };
        let existing = existing(&configured, tables, &contents);
        let names: Vec<(Kind, &str)> = (existing.iter())
            .map(|thing| (thing.kind, thing.name.as_str()))
            .collect();
        assert_eq!(names, [(Kind::Member, "alice"), (Kind::Member, "bob")]);
    }

    #[test]
    fn an_archived_repository_configured_archived_is_compared_by_archived_alone() {
        let existing = thing(
            Kind::Repository,
            "old",
            json!({ "archived": true, "has_wiki": true }),
        );
        let configured = thing(
            Kind::Repository,
            "old",
            json!({ "archived": true, "has_wiki": false }),
        );
        assert_eq!(as_configured(&existing, &configured), configured);
    }

    #[test]
    fn a_repository_configured_unarchived_is_compared_by_its_fields() {
        let existing = thing(
            Kind::Repository,
            "site",
            json!({ "archived": true, "has_wiki": true }),
        );
        let configured = thing(
            Kind::Repository,
            "site",
            json!({ "archived": false, "has_wiki": false }),
        );
        let read = as_configured(&existing, &configured).state;
        assert_eq!(read, json!({ "archived": true, "has_wiki": true }));
    }

    #[test]
    fn a_repository_is_unarchived_first_and_archived_last() {
        let fields = |fields: Value| fields.as_object().cloned().expect("an object");
        let unarchived = json!({ "archived": false, "visibility": "public", "has_wiki": true });
        let expected = [
            Edit::Fields(fields(json!({ "archived": false }))),
            Edit::Fields(fields(json!({ "has_wiki": true }))),
            Edit::Visibility(json!("public")),
        ];
        assert_eq!(edits(fields(unarchived)), expected);
        let archived = json!({ "archived": true, "description": "old" });
        let expected = [
            Edit::Fields(fields(json!({ "description": "old" }))),
            Edit::Fields(fields(json!({ "archived": true }))),
        ];
        assert_eq!(edits(fields(archived)), expected);
    }
}
