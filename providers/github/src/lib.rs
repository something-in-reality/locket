//! `github`: makes the settings and members of an organization, and the repositories of an owner.
//!
//! A place is a user or an organization. GitHub has no place for a mark, so a member or a repository is the
//! locket's once it was wanted: it is deleted when it no longer is. Any other is neither read nor changed,
//! and a field that is left out keeps GitHub's value.

mod client;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use controller::{Change, Controller, Found, Permit, Resources, changed, like};
use http::Method;
use locket::Declared;
use locket::schema::{Error, Name, Result};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::client::Client;

const ORGANIZATION: &str = "organization";

/// What the name of a repository begins with as a resource.
const REPOSITORY: &str = "repository ";

/// The field of a repository that archives it. An archived repository takes no other change.
const ARCHIVED: &str = "archived";

/// The field of a repository that is its owner and its name.
const FULL_NAME: &str = "full_name";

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

/// The fields of a resource, with GitHub's names.
type Fields = Map<String, Value>;

/// The resources of an owner, by name: `organization`, `member <login>` and `repository <name>`, each with
/// its fields.
type Owner = BTreeMap<String, Fields>;

#[derive(Debug, Clone, PartialEq)]
enum Step {
    /// Creates a private repository.
    Create(String),
    /// Sends the fields to the resource with this name: PATCH sets those of the organization or of a
    /// repository, PUT invites a member or gives them theirs, and DELETE removes a member or an
    /// invitation, or deletes a repository.
    Send(Method, String, Option<Fields>),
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
        provider::wanted(declared, &Github::NAME)
    }

    async fn find(
        &self,
        login: &str,
        wanted: &Owner,
        known: &BTreeSet<String>,
    ) -> Result<Resources<Fields>> {
        let client = Client::open().await?;
        let owner: Option<Account> = client.find(&["users", login]).await?;
        let owner = owner.ok_or_else(|| Error::Reject(format!("GitHub has no owner `{login}`")))?;
        let is_organization = owner.kind == "Organization";
        let is_repository = |name: &&String| name.starts_with(REPOSITORY);
        if is_organization {
            self.organizations.borrow_mut().insert(login.to_owned());
        } else if !wanted.keys().all(|name| is_repository(&name)) {
            return Err(Error::Reject(format!(
                "`{login}` is a user, not an organization"
            )));
        }
        let names = names(wanted, known);
        if !is_organization && names.iter().any(is_repository) {
            client.is_of(login).await?;
        }
        let mut resources = Resources::new();
        for name in names {
            let Some(found) = client.find::<Value>(&path(login, name)).await? else {
                continue;
            };
            let found = match name.split_once(' ') {
                Some(("repository", own)) => match renamed(&found, login, own) {
                    None => Found::unmarked(read(&found, FIELDS)),
                    Some(now) if wanted.contains_key(name) => Found::unmarked(now),
                    Some(_) => continue,
                },
                Some(_) => Found::unmarked(read(&found, ["role"])),
                None => Found::ours(read(
                    &found,
                    wanted.get(name).into_iter().flat_map(Map::keys),
                )),
            };
            resources.insert(name.clone(), found);
        }
        Ok(resources)
    }

    fn plan(owner: &Owner, found: &Resources<Fields>) -> Vec<Change<Step>> {
        let made = owner.iter().filter_map(|(name, wanted)| {
            let has = found.get(name).map(|found| &found.state);
            if let Some(now) = has.and_then(|has| has.get(FULL_NAME)?.as_str()) {
                let why = format!("it was renamed to `{now}` on GitHub: name it so in the files");
                return Some(Change::to(name, wanted, Vec::new()).refused(why));
            }
            let send = |method, fields| vec![Step::Send(method, name.clone(), Some(fields))];
            let differing = || {
                let has = has.map_or(Value::Null, |has| Value::Object(has.clone()));
                changed(&has, &Value::Object(wanted.clone()))
            };
            let steps = match name.split_once(' ') {
                Some(("repository", own)) => repository(own, has, wanted),
                _ if differing().is_empty() => Vec::new(),
                Some(_) => send(Method::PUT, wanted.clone()),
                None => send(Method::PATCH, differing()),
            };
            (!steps.is_empty()).then(|| Change::to(name, wanted, steps))
        });
        let unwanted = found.keys().filter(|name| !owner.contains_key(*name));
        let unwanted = unwanted.map(|name| {
            let delete = Step::Send(Method::DELETE, name.clone(), None);
            let deleted = Change::delete(name, vec![delete]);
            match name.starts_with(REPOSITORY) {
                true => deleted.losing("its code, issues and pull requests"),
                false => deleted,
            }
        });
        made.chain(unwanted).collect()
    }

    async fn make(&self, login: &str, step: &Step, permit: &Permit) -> Result<()> {
        let client = Client::open().await?;
        match step {
            Step::Create(name) => {
                let body = json!({ "name": name, "private": true });
                let path: &[&str] = match self.organizations.borrow().contains(login) {
                    true => &["orgs", login, "repos"],
                    false => &["user", "repos"],
                };
                let body = body.as_object();
                client.write(permit, Method::POST, path, body).await
            }
            Step::Send(method, name, fields) => {
                let path = path(login, name);
                let fields = fields.as_ref();
                client.write(permit, method.clone(), &path, fields).await
            }
        }
    }
}

/// Returns the path of the resource `name` in GitHub's API.
fn path<'a>(login: &'a str, name: &'a str) -> Vec<&'a str> {
    match name.split_once(' ') {
        Some(("repository", name)) => vec!["repos", login, name],
        Some((_, user)) => vec!["orgs", login, "memberships", user],
        None => vec!["orgs", login],
    }
}

/// Returns each name of `wanted`, and each other member and repository of `known`. GitHub compares names
/// whatever their case, so one that `wanted` spells otherwise is not another.
fn names<'a>(wanted: &'a Owner, known: &'a BTreeSet<String>) -> Vec<&'a String> {
    let is_other = |name: &&String| {
        let same = |wanted: &String| wanted.eq_ignore_ascii_case(name);
        *name != ORGANIZATION && !wanted.keys().any(same)
    };
    let known = known.iter().filter(is_other);
    wanted.keys().chain(known).collect()
}

/// Returns the [`FULL_NAME`] of `found`, the repository to which the name `name` of `login` leads, if it is
/// another one.
fn renamed(found: &Value, login: &str, name: &str) -> Option<Fields> {
    let now = read(found, [FULL_NAME]);
    let same = |now: &str| now.eq_ignore_ascii_case(&format!("{login}/{name}"));
    let other = now.get(FULL_NAME)?.as_str().is_some_and(|now| !same(now));
    other.then_some(now)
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
    let set = |fields| Step::Send(Method::PATCH, format!("{REPOSITORY}{name}"), Some(fields));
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
