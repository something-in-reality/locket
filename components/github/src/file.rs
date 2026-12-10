//! An owner's file, `accounts/github/<login>.toml`, the things it states, and the plan.
//!
//! ```toml
//! [organization]
//! blog = "012.dev"
//!
//! [members.alice]
//! role = "admin"
//!
//! [repository]            # the settings every repository shares
//! visibility = "private"
//!
//! [repositories.website]  # a repository's own settings, over the shared ones
//! description = "012.dev"
//!
//! [repositories.old]
//! archived = true          # a repository's own table alone archives it
//! ```
//!
//! Each thing's state is the fields the file states of it, by GitHub's names; a field the file
//! leaves out is GitHub's.
//!
//! | Resource | Name | Where the file states its table and not the thing |
//! |---|---|---|
//! | `organization` | the owner's login | exists with its owner: never made or deleted |
//! | `member` | the user's login | deleted |
//! | `repository` | the repository's name | deleted |
//!
//! A table the file leaves out is neither read nor changed. A login or a repository's name is the
//! same in any case. A repository is archived where its own table states `archived = true`, and
//! unarchived where it states `archived = false` or leaves the field out. An archived repository
//! is read-only: one the file states archived is compared by its `archived` alone.

use std::collections::BTreeMap;
use std::str::FromStr;

use locket::schema::provider::Resource;
use locket::schema::{Error, Result};
use provider::account::{read, resource, state};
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

/// The field of a repository that states who can see it.
pub(crate) const VISIBILITY: &str = "visibility";

/// An owner's file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct File {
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

impl FromStr for File {
    type Err = Error;

    /// Parses an owner's file.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] naming what the grammar refuses.
    fn from_str(text: &str) -> Result<File> {
        let file: File = toml::from_str(text)
            .map_err(|error| Error::Reject(format!("invalid owner file: {error}")))?;
        if file.repository.archived.is_some() {
            return Err(Error::Reject(
                "invalid owner file: `archived` is stated of a repository's own table, \
                 `[repositories.<name>]`"
                    .to_owned(),
            ));
        }
        Ok(file)
    }
}

/// The tables an owner's file states whole: what it does not list of one is not the locket's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Tables {
    /// Whether the file states the organization's members.
    pub(crate) members: bool,
    /// Whether the file states the owner's repositories.
    pub(crate) repositories: bool,
}

impl File {
    /// Returns the things the file states of the owner `login`: its organization, each member,
    /// and each repository with its own settings over the shared ones.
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

    /// Returns the tables the file states.
    pub(crate) fn tables(&self) -> Tables {
        Tables {
            members: self.members.is_some(),
            repositories: self.repositories.is_some(),
        }
    }

    /// Returns whether the file states what an organization alone holds.
    pub(crate) fn is_organization(&self) -> bool {
        self.organization.is_some() || self.members.is_some()
    }
}

/// Returns the fields of a thing as the file states them, as the JSON of its state.
fn fields<T: Serialize>(fields: &T) -> Value {
    serde_json::to_value(fields).expect("a thing's fields serialize")
}

/// `[organization]`: the fields of an organization locket sets, by GitHub's names.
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
    /// Returns the role's name, as GitHub names it: `member`, `admin`.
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

/// The fields of a repository locket sets, by GitHub's names.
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
    /// Returns these settings over `shared`: each field this holds, else the field `shared`
    /// holds; and `archived` as this states it, `false` where it does not.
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

/// What an owner holds of the tables its file states.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Held {
    /// The organization's settings, where the file states them.
    pub(crate) organization: Option<Value>,
    /// Each member and its role, where the file states the members.
    pub(crate) members: Vec<(String, Role)>,
    /// Each repository and its settings, where the file states the repositories.
    pub(crate) repositories: Vec<(String, Value)>,
}

/// Returns whether `stated` lists the thing of `kind` named `name` in any case.
fn listed(stated: &[Resource], kind: &str, name: &str) -> bool {
    stated
        .iter()
        .any(|thing| thing.kind == kind && thing.name.eq_ignore_ascii_case(name))
}

/// Returns whether `value` states its repository archived.
fn archived(value: &Value) -> bool {
    value[ARCHIVED] == json!(true)
}

/// Returns what an owner holding `held` holds of `stated`, the things its file states, whose
/// tables are `tables`: each stated thing it holds, by the name the file states it in, and each
/// member or repository a stated table does not list.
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

/// Returns `held` as `stated`, the thing the file states of its name, reads it: a repository held
/// archived that the file states archived by its `archived` alone, so as stated; any other thing
/// by the fields the file states ([`read`]).
pub(crate) fn as_stated(held: &Resource, stated: &Resource) -> Resource {
    let stated_archived = |thing: &Resource| state(thing).is_ok_and(|value| archived(&value));
    if held.kind == REPOSITORY && stated_archived(held) && stated_archived(stated) {
        return stated.clone();
    }
    read(held, stated)
}

#[cfg(test)]
mod tests {
    use expect_test::expect;
    use locket::schema::provider::Change;

    use super::*;

    const FILE: &str = r#"
        [organization]
        blog = "example.org"

        [members.Alice]
        role = "admin"

        [members.bob]
        role = "member"

        [repository]
        visibility = "private"

        [repositories.site]
        description = "the site"

        [repositories.notes]
        archived = true

        [repositories.frozen]
        archived = true

        [repositories.revived]
    "#;

    /// Returns the changes that make an owner holding `held` hold what `file` states.
    fn plan(file: &File, held: &Held) -> Vec<Change> {
        let stated = file.stated("example");
        let holds = holds(&stated, file.tables(), held);
        let holds = holds.into_iter().map(provider::Held::owned).collect();
        provider::changes::<crate::owner::Things>(&stated, holds).expect("a plan")
    }

    fn held() -> Held {
        Held {
            organization: Some(json!({ "blog": "", "name": "Example" })),
            members: vec![
                ("alice".into(), Role::Admin),
                ("carol".into(), Role::Member),
            ],
            repositories: vec![
                (
                    "site".into(),
                    json!({ "description": "", "visibility": "public", "archived": false }),
                ),
                (
                    "notes".into(),
                    json!({ "description": "", "visibility": "public", "archived": false }),
                ),
                (
                    "frozen".into(),
                    json!({ "description": "", "visibility": "public", "archived": true }),
                ),
                (
                    "revived".into(),
                    json!({ "description": "", "visibility": "public", "archived": true }),
                ),
                (
                    "old".into(),
                    json!({ "description": "", "visibility": "public", "archived": false }),
                ),
                (
                    "older".into(),
                    json!({ "description": "", "visibility": "public", "archived": true }),
                ),
            ],
        }
    }

    // Each thing the file states is made or changed; a member or a repository the stated table
    // does not list is deleted; a repository is archived where its own table states it archived
    // and unarchived where it does not; an archived repository stated archived is compared by its
    // `archived` alone.
    #[test]
    fn a_plan_holds_the_owner_to_its_file_and_deletes_what_a_stated_table_does_not_list() {
        let file: File = FILE.parse().expect("an owner's file");
        let changes = plan(&file, &held());
        let lines: Vec<String> = changes.iter().map(ToString::to_string).collect();
        expect![[r#"
            ~ organization example {"blog":""} -> organization example {"blog":"example.org"}
            + member bob {"role":"member"}
            ~ repository notes {"archived":false,"visibility":"public"} -> repository notes {"archived":true,"visibility":"private"}
            ~ repository revived {"archived":true,"visibility":"public"} -> repository revived {"archived":false,"visibility":"private"}
            ~ repository site {"archived":false,"description":"","visibility":"public"} -> repository site {"archived":false,"description":"the site","visibility":"private"}
            - member carol {"role":"member"}
            - repository old {"archived":false,"description":"","visibility":"public"}
            - repository older {"archived":true,"description":"","visibility":"public"}"#]]
        .assert_eq(&lines.join("\n"));
    }

    // A table the file leaves out is neither read nor changed.
    #[test]
    fn a_table_the_file_leaves_out_is_not_changed() {
        let file: File = "[organization]\nblog = \"\""
            .parse()
            .expect("an owner's file");
        assert_eq!(
            file.tables(),
            Tables {
                members: false,
                repositories: false
            }
        );
        assert_eq!(plan(&file, &held()), Vec::new());
        for refused in [
            "[members.a]\nrole = \"owner\"",
            "[repositories.a]\ndeploy-keys = {}",
            "[repository]\narchived = true",
        ] {
            assert!(
                matches!(refused.parse::<File>(), Err(Error::Reject(_))),
                "{refused}"
            );
        }
    }
}
