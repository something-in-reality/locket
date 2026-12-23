//! `github`: makes what the file of each GitHub owner configures: an organization's settings and members,
//! and the owner's repositories.
//!
//! A place is a user or an organization. GitHub has no place for a mark, so a member or a repository is the
//! locket's once the file has named it: it is deleted when the file no longer does. Any other is neither
//! read nor changed, and a field that the file leaves out keeps GitHub's value.

mod client;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use controller::{Change, Controller, Found, Permit, Things, changed, like};
use http::Method;
use locket::Declared;
use locket::schema::{Error, Name, Result};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::client::Client;

const ORGANIZATION: &str = "organization";

/// The field of a repository that archives it. An archived repository takes no other change.
const ARCHIVED: &str = "archived";

/// The fields that are read of each repository.
const FIELDS: [&str; 6] = [
    "description",
    "visibility",
    "has_issues",
    "has_projects",
    "has_wiki",
    ARCHIVED,
];

controller::export!(Github::default());

#[derive(Debug, Default)]
struct Github {
    /// The owners that are organizations, as they were last found.
    organizations: RefCell<BTreeSet<String>>,
}

/// The fields of a thing, with GitHub's names.
type Fields = Map<String, Value>;

/// What the file of an owner configures.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Owner {
    organization: Fields,
    /// Each member's fields, its `role`, by login.
    members: BTreeMap<String, Fields>,
    /// The fields that every repository has unless it has its own.
    repository: Fields,
    repositories: BTreeMap<String, Fields>,
}

impl Owner {
    /// Returns every field of each repository.
    fn repositories(&self) -> impl Iterator<Item = (&String, Fields)> {
        self.repositories.iter().map(|(name, own)| {
            let mut fields = Fields::from_iter([(ARCHIVED.to_owned(), json!(false))]);
            fields.extend(self.repository.clone());
            fields.extend(own.clone());
            (name, fields)
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Step {
    /// Sets these fields of the organization.
    Organize(Fields),
    /// Invites the user, or gives the member these fields.
    Admit(String, Fields),
    /// Removes the member, or withdraws the invitation.
    Dismiss(String),
    /// Creates a private repository.
    Create(String),
    /// Sets these fields of the repository.
    Set(String, Fields),
    /// Deletes the repository.
    Delete(String),
}

/// A user or an organization.
#[derive(Debug, Deserialize)]
struct Account {
    login: String,
    #[serde(default, rename = "type")]
    kind: String,
}

impl Controller for Github {
    const NAME: Name = Name::from_static("github");

    type Wanted = Owner;
    type State = Fields;
    type Step = Step;

    async fn wanted(&self, declared: &Declared) -> Result<BTreeMap<String, Owner>> {
        let owners = declared.declaration.accounts.get(&Github::NAME);
        let owners = owners.into_iter().flatten().map(|(login, settings)| {
            let owner = serde_json::from_str(settings);
            let owner =
                owner.map_err(|error| Error::Reject(format!("owner `{login}`: {error}")))?;
            Ok((login.clone(), owner))
        });
        owners.collect()
    }

    async fn find(
        &self,
        login: &str,
        wanted: &Owner,
        known: &BTreeSet<String>,
    ) -> Result<Things<Fields>> {
        let client = Client::open().await?;
        let owner: Option<Account> = client.find(&["users", login]).await?;
        let owner = owner.ok_or_else(|| Error::Reject(format!("GitHub has no owner `{login}`")))?;
        let is_organization = owner.kind == "Organization";
        if is_organization {
            self.organizations.borrow_mut().insert(login.to_owned());
        } else if !wanted.organization.is_empty() || !wanted.members.is_empty() {
            return Err(Error::Reject(format!(
                "`{login}` is a user, not an organization"
            )));
        }
        let mut things = Things::new();
        if !wanted.organization.is_empty() {
            let found: Option<Value> = client.find(&["orgs", login]).await?;
            let fields = read(&found.unwrap_or_default(), wanted.organization.keys());
            things.insert(ORGANIZATION.to_owned(), Found::ours(fields));
        }
        for user in names("member ", wanted.members.keys(), known) {
            let path = ["orgs", login, "memberships", user];
            if let Some(membership) = client.find::<Value>(&path).await? {
                let role = read(&membership, ["role"]);
                things.insert(format!("member {user}"), Found::unmarked(role));
            }
        }
        let repositories = names("repository ", wanted.repositories.keys(), known);
        if !is_organization && !repositories.is_empty() {
            client.is_of(login).await?;
        }
        for name in repositories {
            if let Some(repository) = client.find::<Value>(&["repos", login, name]).await? {
                let fields = Found::unmarked(read(&repository, FIELDS));
                things.insert(format!("repository {name}"), fields);
            }
        }
        Ok(things)
    }

    fn plan(owner: &Owner, found: &Things<Fields>) -> Vec<Change<Step>> {
        let state = |thing: &str| found.get(thing).map(|found| &found.state);
        let organization = change(
            ORGANIZATION,
            state(ORGANIZATION),
            &owner.organization,
            Step::Organize,
        );
        let members = owner.members.iter().filter_map(|(user, wanted)| {
            let thing = format!("member {user}");
            change(&thing, state(&thing), wanted, |_| {
                Step::Admit(user.clone(), wanted.clone())
            })
        });
        let repositories = owner.repositories().filter_map(|(name, wanted)| {
            let thing = format!("repository {name}");
            let steps = repository(name, state(&thing), &wanted);
            (!steps.is_empty()).then(|| Change::to(thing, &wanted, steps))
        });
        let unwanted = found
            .keys()
            .filter_map(|thing| match thing.split_once(' ')? {
                ("member", user) if !owner.members.contains_key(user) => {
                    Some(Change::delete(thing, vec![Step::Dismiss(user.to_owned())]))
                }
                ("repository", name) if !owner.repositories.contains_key(name) => {
                    let deleted = Change::delete(thing, vec![Step::Delete(name.to_owned())]);
                    Some(deleted.losing("its code, issues and pull requests"))
                }
                _ => None,
            });
        let wanted = organization.into_iter().chain(members).chain(repositories);
        wanted.chain(unwanted).collect()
    }

    async fn make(&self, login: &str, step: &Step, permit: &Permit) -> Result<()> {
        let member = |user| ["orgs", login, "memberships", user];
        let repository = |name| ["repos", login, name];
        let client = Client::open().await?;
        let write =
            async |method, path: &[&str], body| client.write(permit, method, path, body).await;
        match step {
            Step::Organize(fields) => write(Method::PATCH, &["orgs", login], Some(fields)).await,
            Step::Admit(user, fields) => write(Method::PUT, &member(user), Some(fields)).await,
            Step::Dismiss(user) => write(Method::DELETE, &member(user), None).await,
            Step::Create(name) => {
                let body = json!({ "name": name, "private": true });
                let path: &[&str] = match self.organizations.borrow().contains(login) {
                    true => &["orgs", login, "repos"],
                    false => &["user", "repos"],
                };
                write(Method::POST, path, body.as_object()).await
            }
            Step::Set(name, fields) => write(Method::PATCH, &repository(name), Some(fields)).await,
            Step::Delete(name) => write(Method::DELETE, &repository(name), None).await,
        }
    }
}

/// Returns each name of `wanted`, and each other that `known` has after `kind`. GitHub compares names
/// whatever their case, so one that `wanted` spells otherwise is not another.
fn names<'a>(
    kind: &str,
    wanted: impl Iterator<Item = &'a String>,
    known: &'a BTreeSet<String>,
) -> Vec<&'a str> {
    let mut names: Vec<&str> = wanted.map(String::as_str).collect();
    for name in known.iter().filter_map(|thing| thing.strip_prefix(kind)) {
        if !names.iter().any(|wanted| wanted.eq_ignore_ascii_case(name)) {
            names.push(name);
        }
    }
    names
}

/// Returns the change of `thing` to `wanted` by the step that `step` returns for the fields that differ, if
/// any does.
fn change(
    thing: &str,
    found: Option<&Fields>,
    wanted: &Fields,
    step: impl FnOnce(Fields) -> Step,
) -> Option<Change<Step>> {
    let found = found.map_or(Value::Null, |found| Value::Object(found.clone()));
    let differing = changed(&found, &Value::Object(wanted.clone()));
    (!differing.is_empty()).then(|| Change::to(thing, wanted, vec![step(differing)]))
}

/// Returns the steps that turn `found` into the repository `wanted`, called `name`: it is created private,
/// unarchived before its other fields change, and archived after them. One that is archived and stays so is
/// not changed.
fn repository(name: &str, found: Option<&Fields>, wanted: &Fields) -> Vec<Step> {
    let archive = |archived: bool| Fields::from_iter([(ARCHIVED.to_owned(), json!(archived))]);
    let mut created = archive(false);
    created.insert("visibility".to_owned(), json!("private"));
    let has = found.unwrap_or(&created);
    let archived = |fields: &Fields| fields.get(ARCHIVED) == Some(&json!(true));
    if archived(has) && archived(wanted) {
        return Vec::new();
    }
    let set = |fields| Step::Set(name.to_owned(), fields);
    let mut differing = changed(&Value::Object(has.clone()), &Value::Object(wanted.clone()));
    differing.remove(ARCHIVED);
    let mut steps = Vec::new();
    if found.is_none() {
        steps.push(Step::Create(name.to_owned()));
    }
    if archived(has) {
        steps.push(set(archive(false)));
    }
    if !differing.is_empty() {
        steps.push(set(differing));
    }
    if archived(wanted) {
        steps.push(set(archive(true)));
    }
    steps
}

/// Returns the fields `names` of `object`. A text that is not set is empty, as it is written.
fn read(object: &Value, names: impl IntoIterator<Item = impl AsRef<str>>) -> Fields {
    let names = names
        .into_iter()
        .map(|name| (name.as_ref().to_owned(), Value::Null));
    let Value::Object(mut fields) = like(object, &Value::Object(names.collect())) else {
        return Fields::new();
    };
    let unset = fields.values_mut().filter(|value| value.is_null());
    unset.for_each(|value| *value = json!(""));
    fields
}

#[cfg(test)]
mod tests;
