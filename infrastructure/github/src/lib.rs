//! `github`: makes what the file of each GitHub owner configures: an organization's settings and
//! members, and the owner's repositories.
//!
//! It is a [`Controller`] whose place is an owner, `accounts.github.<login>`, a user or an
//! organization. Nobody calls it. An owner's things are:
//!
//! | Thing | What it is | Whose |
//! |---|---|---|
//! | `organization` | The organization's settings that the file configures | The owner's: never created or deleted |
//! | `member <login>` | A membership, or an invitation to one | [Unmarked](controller::Whose::Unmarked) |
//! | `repository <name>` | A repository | Unmarked |
//!
//! GitHub has no place for a mark, so a member or a repository is the locket's once the file has
//! named it: it is deleted when the file no longer does, and one that the file never named is left
//! alone. A table that the file leaves out, and an owner that it no longer has, is left as it is. A
//! field that it leaves out keeps GitHub's value. Names are compared whatever their case.

mod client;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use bindings::exports::locket::controller::look;
use bindings::exports::wasi::cli::run;
use controller::{Change, Controller, Found, Permit, Things, changed, like};
use http::Method;
use locket::Declared;
use locket::schema::{Error, Name, Report, Result};
use provider::http::Write;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::client::Client;

/// The organization's settings as a thing.
const ORGANIZATION: &str = "organization";

/// The field of a repository that archives it. An archived repository takes no other change.
const ARCHIVED: &str = "archived";

/// The fields of a repository that are read of each one.
const FIELDS: [&str; 6] = [
    "description",
    "visibility",
    "has_issues",
    "has_projects",
    "has_wiki",
    ARCHIVED,
];

/// The component, whose `wasi:cli/run` is the loop of the controller.
struct Component;

impl run::Guest for Component {
    async fn run() -> std::result::Result<(), ()> {
        let Err(error) = controller::run(Github::default()).await;
        eprintln!("{}", Report::new(&error));
        Err(())
    }
}

impl look::Guest for Component {
    async fn look(declaration: Vec<u8>) -> Result<Vec<Vec<u8>>> {
        controller::look(Github::default(), declaration).await
    }
}

/// The controller of the owners.
#[derive(Debug, Default)]
struct Github {
    /// The owners that are organizations, as they were last found.
    organizations: RefCell<BTreeSet<String>>,
}

/// The fields of a thing, with GitHub's names.
type Fields = Map<String, Value>;

/// What an owner's file configures.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Settings {
    organization: Fields,
    /// Each member's fields, its `role`, by login.
    members: Option<BTreeMap<String, Fields>>,
    /// The fields that every repository has unless it has its own.
    repository: Fields,
    repositories: Option<BTreeMap<String, Fields>>,
}

/// What is wanted of an owner.
#[derive(Debug, Clone, Default, PartialEq)]
struct Owner {
    login: String,
    organization: Fields,
    members: Option<BTreeMap<String, Fields>>,
    repositories: Option<BTreeMap<String, Fields>>,
}

impl Owner {
    /// Returns what `settings` want of the owner `login`: each repository has the shared fields under
    /// its own, and is archived only if one of them says so.
    fn new(login: &str, settings: Settings) -> Owner {
        let shared = settings.repository;
        let repositories = settings.repositories.map(|repositories| {
            let repositories = repositories.into_iter().map(|(name, own)| {
                let mut fields = Fields::from_iter([(ARCHIVED.to_owned(), json!(false))]);
                fields.extend(shared.clone());
                fields.extend(own);
                (name, fields)
            });
            repositories.collect()
        });
        Owner {
            login: login.to_owned(),
            organization: settings.organization,
            members: settings.members,
            repositories,
        }
    }
}

/// A step of a change.
#[derive(Debug, Clone, PartialEq)]
enum Step {
    /// Creates a private repository of the name.
    Create(String),
    /// Makes the write.
    Write(Write),
}

/// A user or an organization, as GitHub returns it.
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
            let settings = serde_json::from_str(settings);
            let settings =
                settings.map_err(|error| Error::Reject(format!("owner `{login}`: {error}")))?;
            Ok((login.clone(), Owner::new(login, settings)))
        });
        owners.collect()
    }

    async fn find(&self, login: &str, wanted: &Owner) -> Result<Things<Fields>> {
        let client = Client::open().await?;
        let owner: Option<Account> = client.find(&["users", login]).await?;
        let owner = owner.ok_or_else(|| Error::Reject(format!("GitHub has no owner `{login}`")))?;
        let is_organization = owner.kind == "Organization";
        if !is_organization && (!wanted.organization.is_empty() || wanted.members.is_some()) {
            return Err(Error::Reject(format!(
                "`{login}` is a user, not an organization"
            )));
        }
        let mut things = Things::new();
        if is_organization {
            self.organizations.borrow_mut().insert(login.to_owned());
        }
        if !wanted.organization.is_empty() {
            let found: Option<Value> = client.find(&["orgs", login]).await?;
            let fields = read(&found.unwrap_or_default(), wanted.organization.keys());
            things.insert(ORGANIZATION.to_owned(), Found::ours(fields));
        }
        if let Some(wanted) = &wanted.members {
            for (user, role) in members(&client, login, wanted.keys()).await? {
                let role = Fields::from_iter([("role".to_owned(), json!(role))]);
                let thing = format!("member {}", spelled(&user, wanted.keys()));
                things.insert(thing, Found::unmarked(role));
            }
        }
        if let Some(wanted) = &wanted.repositories {
            for repository in repositories(&client, login, is_organization).await? {
                let name = repository["name"].as_str().unwrap_or_default();
                let thing = format!("repository {}", spelled(name, wanted.keys()));
                things.insert(thing, Found::unmarked(read(&repository, FIELDS)));
            }
        }
        Ok(things)
    }

    fn plan(owner: &Owner, found: &Things<Fields>) -> Vec<Change<Step>> {
        let login = owner.login.as_str();
        let state = |thing: &str| found.get(thing).map(|found| &found.state);
        let organization = change(
            ORGANIZATION,
            state(ORGANIZATION),
            &owner.organization,
            |fields| {
                vec![Step::Write(Write::new(
                    Method::PATCH,
                    &["orgs", login],
                    Some(fields),
                ))]
            },
        );
        let members = owner.members.iter().flatten().filter_map(|(user, wanted)| {
            let thing = format!("member {user}");
            let path = ["orgs", login, "memberships", user];
            change(&thing, state(&thing), wanted, |_| {
                let role = Value::Object(wanted.clone());
                vec![Step::Write(Write::new(Method::PUT, &path, Some(role)))]
            })
        });
        let repositories = owner.repositories.iter().flatten();
        let repositories = repositories.filter_map(|(name, wanted)| {
            let thing = format!("repository {name}");
            let steps = repository(&["repos", login, name], state(&thing), wanted);
            (!steps.is_empty()).then(|| Change::to(thing, wanted, steps))
        });
        let unwanted = found.keys().filter_map(|thing| {
            let (path, wanted, loses) = match thing.split_once(' ')? {
                ("member", user) => {
                    let members = owner.members.as_ref()?;
                    (
                        vec!["orgs", login, "memberships", user],
                        members.contains_key(user),
                        None,
                    )
                }
                (_, name) => {
                    let repositories = owner.repositories.as_ref()?;
                    (
                        vec!["repos", login, name],
                        repositories.contains_key(name),
                        Some("its code, issues and pull requests"),
                    )
                }
            };
            let delete = || Step::Write(Write::new(Method::DELETE, &path, None));
            let deleted = || Change::delete(thing, vec![delete()]);
            (!wanted).then(|| match loses {
                Some(loses) => deleted().losing(loses),
                None => deleted(),
            })
        });
        let wanted = organization.into_iter().chain(members).chain(repositories);
        wanted.chain(unwanted).collect()
    }

    async fn make(&self, login: &str, step: &Step, permit: &Permit) -> Result<()> {
        let write = match step {
            Step::Write(write) => write.clone(),
            Step::Create(name) => {
                let body = json!({ "name": name, "private": true });
                let organization = self.organizations.borrow().contains(login);
                let path = if organization {
                    vec!["orgs", login, "repos"]
                } else {
                    vec!["user", "repos"]
                };
                Write::new(Method::POST, &path, Some(body))
            }
        };
        Client::open().await?.write(permit, &write).await
    }
}

/// Returns the change of `thing` from `found` to `wanted`, with the steps that `steps` returns for the
/// fields that differ, or `None` where none does.
fn change(
    thing: &str,
    found: Option<&Fields>,
    wanted: &Fields,
    steps: impl FnOnce(Value) -> Vec<Step>,
) -> Option<Change<Step>> {
    let found = found.map_or(Value::Null, |found| Value::Object(found.clone()));
    let differing = changed(&found, &Value::Object(wanted.clone()));
    let steps = (!differing.is_empty()).then(|| steps(Value::Object(differing)))?;
    Some(Change::to(thing, wanted, steps))
}

/// Returns the steps that turn `found` into the repository `wanted` at `path`: it is created private,
/// unarchived before its other fields change, and archived after them. One that is archived and stays
/// so is not changed.
fn repository(path: &[&str], found: Option<&Fields>, wanted: &Fields) -> Vec<Step> {
    let created = Fields::from_iter([
        ("visibility".to_owned(), json!("private")),
        (ARCHIVED.to_owned(), json!(false)),
    ]);
    let has = found.unwrap_or(&created);
    let archived = |fields: &Fields| fields.get(ARCHIVED) == Some(&json!(true));
    if archived(has) && archived(wanted) {
        return Vec::new();
    }
    let patch = |fields: Value| Step::Write(Write::new(Method::PATCH, path, Some(fields)));
    let mut differing = changed(&Value::Object(has.clone()), &Value::Object(wanted.clone()));
    differing.remove(ARCHIVED);
    let mut steps = Vec::new();
    if let (None, Some(name)) = (found, path.last()) {
        steps.push(Step::Create((*name).to_owned()));
    }
    if archived(has) {
        steps.push(patch(json!({ "archived": false })));
    }
    if !differing.is_empty() {
        steps.push(patch(Value::Object(differing)));
    }
    if archived(wanted) {
        steps.push(patch(json!({ "archived": true })));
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

/// Returns `name` as `wanted` spells it, or as it is where none does.
fn spelled<'a>(name: &'a str, mut wanted: impl Iterator<Item = &'a String>) -> &'a str {
    wanted
        .find(|wanted| wanted.eq_ignore_ascii_case(name))
        .map_or(name, |wanted| wanted)
}

/// Returns each member of the organization `login` with its role, and each of `wanted` that is invited
/// to be one.
async fn members(
    client: &Client,
    login: &str,
    wanted: impl Iterator<Item = &String>,
) -> Result<Vec<(String, String)>> {
    let mut members = Vec::new();
    for role in ["admin", "member"] {
        let users: Vec<Account> = client
            .list(&["orgs", login, "members"], ("role", role))
            .await?;
        members.extend(users.into_iter().map(|user| (user.login, role.to_owned())));
    }
    for user in wanted {
        if members
            .iter()
            .any(|(member, _)| member.eq_ignore_ascii_case(user))
        {
            continue;
        }
        let path = ["orgs", login, "memberships", user];
        if let Some(membership) = client.find::<Value>(&path).await? {
            let role = membership["role"].as_str().unwrap_or_default();
            members.push((user.clone(), role.to_owned()));
        }
    }
    Ok(members)
}

/// Returns the repositories that `login` owns.
///
/// # Errors
///
/// Returns [`Error::Reject`] for a user whom the token is not of, whose repositories it cannot list.
async fn repositories(client: &Client, login: &str, organization: bool) -> Result<Vec<Value>> {
    if organization {
        return client
            .list(&["orgs", login, "repos"], ("type", "all"))
            .await;
    }
    let user: Option<Account> = client.find(&["user"]).await?;
    if user.is_none_or(|user| !user.login.eq_ignore_ascii_case(login)) {
        return Err(Error::Reject(format!(
            "the token is not of the user `{login}`"
        )));
    }
    client
        .list(&["user", "repos"], ("affiliation", "owner"))
        .await
}

/// The wit-bindgen bindings of the world in `world.wit`, and the export of [`Component`].
mod bindings {
    #![expect(
        unsafe_code,
        reason = "wit-bindgen generates the canonical ABI's unsafe glue"
    )]

    use super::Component;

    wit_bindgen::generate!({
        path: ["../../core/locket/wit", "world.wit"],
        world: "locket:github-component/github",
        with: {
            "locket:kernel/types@3.0.0": ::locket::types,
            "locket:kernel/host@3.0.0": ::locket::host,
            "locket:database/types@3.0.0": ::locket::database::types,
            "locket:database/read@3.0.0": ::locket::database::read,
            "locket:database/write@3.0.0": ::locket::database::write,
            "locket:key/open@3.0.0": ::locket::key::open,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:http/client@0.3.2": ::wasip3::http::client,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(Component with_types_in self);
}

#[cfg(test)]
mod tests;
