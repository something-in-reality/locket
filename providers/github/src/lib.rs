//! `github`: makes the settings and members of an organization, and the repositories of an owner.
//!
//! A place is a user or an organization. A repository is the locket's if its variable `LOCKET`, which only
//! its collaborators can read, has the locket's mark. One without it that the files name gets it. The
//! members are one resource, the whole list, so whoever it lacks is removed. A field that is left out keeps
//! GitHub's value.

mod client;

use std::collections::{BTreeMap, BTreeSet};

use controller::{Change, Controller, Facts, Found, Permit, Resources, changed, like};
use futures::future::try_join_all;
use futures::try_join;
use http::Method;
use locket::Declared;
use locket::schema::{Error, Result};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::client::Client;

/// The resource that is all the members of an organization, each login with its role.
const MEMBERS: &str = "members";

/// What the name of a repository begins with as a resource.
const REPOSITORY: &str = "repository ";

/// The field of a repository that archives it. An archived repository takes no other change.
const ARCHIVED: &str = "archived";

/// The field of a repository that is its owner and its name.
const FULL_NAME: &str = "full_name";

/// The variable of a repository's workflows that holds the locket's mark.
const LOCKET: &str = "LOCKET";

/// The field that says whether a repository has the mark.
const MARKED: &str = "marked";

/// The fields that are read of each repository.
const FIELDS: [&str; 6] = [
    "description",
    "visibility",
    "has_issues",
    "has_projects",
    "has_wiki",
    ARCHIVED,
];

controller::export!(Github);

struct Github;

/// The fields of a resource, with GitHub's names.
type Fields = Map<String, Value>;

/// The resources of an owner, by name: `organization`, [`MEMBERS`] and `repository <name>`, each with its
/// fields.
type Owner = BTreeMap<String, Fields>;

#[derive(Debug, Clone, PartialEq)]
enum Step {
    /// Creates a private repository.
    Create(String),
    Change(Repository),
    /// Deletes a repository.
    Delete(String),
    /// Sets fields of the organization.
    Set(Fields),
    /// Gives the user with this login the role, and invites them if they are no member.
    Admit(String, Value),
    /// Removes the member with this login, or takes their invitation back.
    Remove(String),
}

/// An owner that is open.
struct Place {
    client: Client,
    login: String,
    is_organization: bool,
    mark: String,
}

/// A user or an organization.
#[derive(Debug, Deserialize)]
struct Account {
    login: String,
    #[serde(default, rename = "type")]
    kind: String,
}

/// The change of a repository that exists. While it is archived it takes no other, so it is archived last,
/// and also where the mark or a field was refused: none is left open for that.
#[derive(Debug, Clone, PartialEq)]
struct Repository {
    name: String,
    unarchive: bool,
    /// Whether it gets the mark.
    mark: bool,
    /// The other fields that change.
    fields: Fields,
    archive: bool,
}

impl Controller for Github {
    type Place = Place;
    type Wanted = Owner;
    type State = Fields;
    type Step = Step;

    async fn wanted(&self, declared: &Declared, _: &Facts) -> Result<BTreeMap<String, Owner>> {
        let mut owners: BTreeMap<String, Owner> = provider::wanted(declared)?;
        let resources = owners.values_mut().flatten();
        for (_, fields) in resources.filter(|(name, _)| name.starts_with(REPOSITORY)) {
            fields.insert(MARKED.to_owned(), json!(true));
        }
        Ok(owners)
    }

    async fn open(&self, login: &str) -> Result<Place> {
        let client = Client::open().await?;
        let owner: Option<Account> = client.find(&["users", login]).await?;
        let owner = owner.ok_or_else(|| Error::Reject(format!("GitHub has no owner `{login}`")))?;
        let is_organization = owner.kind == "Organization";
        if !is_organization {
            client.is_of(login).await?;
        }
        Ok(Place {
            client,
            login: login.to_owned(),
            is_organization,
            mark: provider::mark()?,
        })
    }

    async fn find(&self, place: &Place, wanted: &Owner) -> Result<Resources<Fields>> {
        let mut names = wanted.keys();
        if !place.is_organization && !names.all(|name| name.starts_with(REPOSITORY)) {
            let why = format!("`{}` is a user, not an organization", place.login);
            return Err(Error::Reject(why));
        }
        let others = others(place, wanted);
        let named = wanted.iter().map(async |(name, wanted)| {
            let found = found(place, name, wanted).await?;
            Ok::<_, Error>(found.map(|found| (name.clone(), found)))
        });
        let (mut resources, named) = try_join!(others, try_join_all(named))?;
        resources.extend(named.into_iter().flatten());
        Ok(resources)
    }

    fn plan(owner: &Owner, found: &Resources<Fields>) -> Vec<Change<Fields, Step>> {
        let made = owner.iter().filter_map(|(name, wanted)| {
            let has = found.get(name).map(|found| &found.state);
            if let Some(now) = has.and_then(|has| has.get(FULL_NAME)?.as_str()) {
                let why = format!("it was renamed to `{now}` on GitHub: name it so in the files");
                return Some(Change::to(name, wanted.clone(), Vec::new()).refused(why));
            }
            if name == MEMBERS {
                return members(has.unwrap_or(&Fields::new()), wanted);
            }
            let steps = match name.strip_prefix(REPOSITORY) {
                Some(own) => repository(own, has, wanted),
                None => {
                    let has = Value::Object(has.cloned().unwrap_or_default());
                    let differing = changed(&has, &Value::Object(wanted.clone()));
                    let set = (!differing.is_empty()).then_some(Step::Set(differing));
                    set.into_iter().collect()
                }
            };
            (!steps.is_empty()).then(|| Change::to(name, wanted.clone(), steps))
        });
        // What the files still call by the name that it had stays.
        let renamed = found.values().filter_map(|found| {
            let now = found.state.get(FULL_NAME)?.as_str()?;
            now.rsplit('/').next()
        });
        let renamed: BTreeSet<&str> = renamed.collect();
        let unwanted = found.keys().filter(|name| !owner.contains_key(*name));
        let deleted = unwanted.filter_map(|name| {
            let own = name.strip_prefix(REPOSITORY);
            let own = own.filter(|own| !renamed.contains(own))?;
            let deleted = Change::delete(name, vec![Step::Delete(own.to_owned())]);
            Some(deleted.losing("its code, issues and pull requests"))
        });
        made.chain(deleted).collect()
    }

    async fn make(&self, place: &Place, step: &Step, permit: &Permit) -> Result<()> {
        let (client, login) = (&place.client, place.login.as_str());
        match step {
            Step::Create(name) => {
                let body = json!({ "name": name, "private": true });
                let path: &[&str] = match place.is_organization {
                    true => &["orgs", login, "repos"],
                    false => &["user", "repos"],
                };
                let body = body.as_object();
                client.write(permit, Method::POST, path, body).await
            }
            Step::Change(repository) => {
                let path = ["repos", login, &repository.name];
                let set = async |fields: &Fields| {
                    let method = Method::PATCH;
                    client.write(permit, method, &path, Some(fields)).await
                };
                if repository.unarchive {
                    set(&archived(false)).await?;
                }
                let changed = async {
                    if repository.mark {
                        client
                            .set_mark(
                                permit,
                                login,
                                &repository.name,
                                &place.mark,
                                repository.archive,
                            )
                            .await?;
                    }
                    if !repository.fields.is_empty() {
                        set(&repository.fields).await?;
                    }
                    Ok(())
                };
                let changed: Result<()> = changed.await;
                if repository.archive {
                    let archived = set(&archived(true)).await;
                    return changed.and(archived);
                }
                changed
            }
            Step::Delete(name) => {
                let path = ["repos", login, name];
                client.write(permit, Method::DELETE, &path, None).await
            }
            Step::Set(fields) => {
                let path = ["orgs", login];
                client
                    .write(permit, Method::PATCH, &path, Some(fields))
                    .await
            }
            Step::Admit(user, role) => {
                let role = Fields::from_iter([("role".to_owned(), role.clone())]);
                let path = ["orgs", login, "memberships", user];
                client.write(permit, Method::PUT, &path, Some(&role)).await
            }
            Step::Remove(user) => {
                let path = ["orgs", login, "memberships", user];
                client.write(permit, Method::DELETE, &path, None).await
            }
        }
    }
}

/// Returns the resource `name` of `place`, of which `wanted` are fields, if it exists.
async fn found(place: &Place, name: &str, wanted: &Fields) -> Result<Option<Found<Fields>>> {
    let (client, login) = (&place.client, place.login.as_str());
    if name == MEMBERS {
        let members = client.members(login).await?;
        return Ok(Some(Found::ours(spelled(members, wanted))));
    }
    let Some(found) = client.find::<Value>(&path(login, name)).await? else {
        return Ok(None);
    };
    let Some(own) = name.strip_prefix(REPOSITORY) else {
        return Ok(Some(Found::ours(read(&found, wanted.keys()))));
    };
    if let Some(now) = renamed(&found, login, own) {
        return Ok(Some(Found::ours(now)));
    }
    let has = client.mark(login, own).await?;
    Ok(Some(Found {
        state: marked(&found, has.is_some()),
        ours: has.is_none_or(|has| has == place.mark),
    }))
}

/// Returns each repository of `place` that has the locket's mark and that `wanted` does not name.
async fn others(place: &Place, wanted: &Owner) -> Result<Resources<Fields>> {
    let (client, login) = (&place.client, place.login.as_str());
    let all = client.repositories(login, place.is_organization).await?;
    let others = all.into_iter().filter_map(|repository| {
        let name = repository["name"].as_str()?.to_owned();
        let named = |it: &String| {
            let it = it.strip_prefix(REPOSITORY);
            it.is_some_and(|it| it.eq_ignore_ascii_case(&name))
        };
        (!wanted.keys().any(named)).then_some((name, repository))
    });
    let read = others.map(async |(name, repository)| {
        let has = client.mark(login, &name).await?;
        let ours = has.is_some_and(|has| has == place.mark);
        let resource = || Found::ours(marked(&repository, true));
        Ok::<_, Error>(ours.then(|| (format!("{REPOSITORY}{name}"), resource())))
    });
    Ok(try_join_all(read).await?.into_iter().flatten().collect())
}

/// Returns the fields of the repository `found`, which is `marked` or not.
fn marked(found: &Value, marked: bool) -> Fields {
    let mut fields = read(found, FIELDS);
    fields.insert(MARKED.to_owned(), json!(marked));
    fields
}

/// Returns the path of the resource `name`, a repository or the organization, in GitHub's API.
fn path<'a>(login: &'a str, name: &'a str) -> Vec<&'a str> {
    match name.strip_prefix(REPOSITORY) {
        Some(name) => vec!["repos", login, name],
        None => vec!["orgs", login],
    }
}

/// Returns `found`, the role of each member by login, each login spelled as `wanted` spells it: GitHub
/// compares logins whatever their case.
fn spelled(found: Fields, wanted: &Fields) -> Fields {
    let spelled = found.into_iter().map(|(login, role)| {
        let mut same = wanted.keys().filter(|it| it.eq_ignore_ascii_case(&login));
        (same.next().cloned().unwrap_or(login), role)
    });
    spelled.collect()
}

/// Returns the change that turns the members `found` into those `wanted`, if they differ. Removing somebody
/// takes a deploy that names it, so that who was added on GitHub is not removed unseen.
fn members(found: &Fields, wanted: &Fields) -> Option<Change<Fields, Step>> {
    let admitted = wanted
        .iter()
        .filter(|(login, role)| found.get(*login) != Some(role));
    let admitted = admitted.map(|(login, role)| Step::Admit(login.clone(), role.clone()));
    let removed: Vec<&String> = found
        .keys()
        .filter(|it| !wanted.contains_key(*it))
        .collect();
    let steps = admitted.chain(removed.iter().map(|&login| Step::Remove(login.clone())));
    let change = Change::to(MEMBERS, wanted.clone(), steps.collect());
    let names: Vec<String> = removed.iter().map(|login| format!("`{login}`")).collect();
    let change = match names.is_empty() {
        true => change,
        false => change.losing(format!("the access of {}", names.join(", "))),
    };
    change
        .steps
        .as_ref()
        .is_ok_and(|steps| !steps.is_empty())
        .then_some(change)
}

/// Returns the [`FULL_NAME`] of `found`, the repository to which the name `name` of `login` leads, if it is
/// another one.
fn renamed(found: &Value, login: &str, name: &str) -> Option<Fields> {
    let now = read(found, [FULL_NAME]);
    let same = |now: &str| now.eq_ignore_ascii_case(&format!("{login}/{name}"));
    let other = now.get(FULL_NAME)?.as_str().is_some_and(|now| !same(now));
    other.then_some(now)
}

/// Returns the steps that turn `found` into the repository `wanted`, called `name`, which is created
/// private. One that has the mark, is archived and stays so is not changed.
fn repository(name: &str, found: Option<&Fields>, wanted: &Fields) -> Vec<Step> {
    let mut created = archived(false);
    created.insert("visibility".to_owned(), json!("private"));
    created.insert(MARKED.to_owned(), json!(false));
    let has = found.unwrap_or(&created);
    let is_archived = |fields: &Fields| fields.get(ARCHIVED) == Some(&json!(true));
    let mut fields = changed(&Value::Object(has.clone()), &Value::Object(wanted.clone()));
    fields.remove(ARCHIVED);
    let change = Repository {
        name: name.to_owned(),
        unarchive: is_archived(has),
        mark: fields.remove(MARKED).is_some(),
        fields,
        archive: is_archived(wanted),
    };
    let frozen = change.unarchive && change.archive && !change.mark;
    let same = !change.unarchive && !change.archive && !change.mark && change.fields.is_empty();
    let create = found.is_none().then(|| Step::Create(name.to_owned()));
    let change = (!frozen && !same).then_some(Step::Change(change));
    create.into_iter().chain(change).collect()
}

/// Returns the field that archives a repository, or makes it writable again.
fn archived(archived: bool) -> Fields {
    Fields::from_iter([(ARCHIVED.to_owned(), json!(archived))])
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
