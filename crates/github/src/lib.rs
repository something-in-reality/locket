//! The provider of organizations, their members, and repositories at
//! [GitHub](https://docs.github.com/en/rest).

use std::collections::{BTreeMap, BTreeSet};

use locket_provider::{Kind, Resource, Stop, Vendor, added, contains};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

locket_provider::component!(crate::provide, api);

/// The declared organizations and repositories, as `github` in the configuration has them.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Declared {
    #[serde(default)]
    organizations: BTreeMap<String, Organization>,
    /// The settings by the name, such as `alice/notes`, with the names and values of the API.
    #[serde(default)]
    repositories: BTreeMap<String, Map<String, Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Organization {
    /// The settings, such as `billing_email`, with the names and values of the API.
    #[serde(default)]
    settings: Map<String, Value>,
    /// The roles by the names of the users.
    members: BTreeMap<String, Role>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Role {
    Admin,
    Member,
}

/// The names and settings of the declared repositories by their names in lower case.
type Repositories<'a> = BTreeMap<String, (&'a String, &'a Map<String, Value>)>;

/// Makes the organizations and repositories the declared ones.
///
/// # Errors
///
/// Returns why it can't continue.
pub fn provide(declared: &Declared, vendor: &mut Vendor) -> Result<(), Stop> {
    let Declared { organizations, repositories } = declared;
    // r[provider.first]
    let first = organizations.iter().map(|(name, it)| check_organization(vendor, name, it));
    let first = first.collect::<Result<Vec<_>, _>>()?;
    let organizations: BTreeSet<_> = organizations.keys().map(|name| name.to_lowercase()).collect();
    let repositories = repositories.iter().map(|(name, it)| (name.to_lowercase(), (name, it)));
    let repositories: Repositories = repositories.collect();
    let owners = repositories.keys().filter_map(|name| name.split('/').next());
    let owners: BTreeSet<_> = owners.chain(organizations.iter().map(String::as_str)).collect();
    let then = owners
        .into_iter()
        .map(|owner| check_owner(vendor, owner, organizations.contains(owner), &repositories));
    let then = then.collect::<Result<Vec<_>, _>>()?;
    first.into_iter().try_for_each(|change| change(vendor))?;
    then.into_iter().try_for_each(|change| change(vendor))
}

/// Checks an organization, and returns what makes its settings and members the declared ones.
fn check_organization<'a>(
    vendor: &mut Vendor,
    name: &'a str,
    Organization { settings, members }: &'a Organization,
) -> Result<impl FnOnce(&mut Vendor) -> Result<(), Stop> + use<'a>, Stop> {
    let path = format!("api/orgs/{name}");
    let organization = vendor.get(&path)?;
    if organization["login"].is_null() {
        return Err(Stop::Failed(format!("the token does not reach `{name}` at GitHub")));
    }
    let name_of = move |login: &str| format!("{name}/{}", login.to_lowercase());
    let mut present = Kind { name: "member", present: BTreeMap::new() };
    let lists = [("members?role=admin", "admin"), ("members?role=member", "member")];
    for (list, role) in lists.into_iter().chain([("invitations?role=all", "member")]) {
        for user in vendor.list(&format!("{path}/{list}&per_page=100"), "")? {
            // One who is invited has a role, which is `admin` or `direct_member`.
            let role = if user["role"] == "admin" { "admin" } else { role };
            // One who is invited by email has no name.
            let Some(login) = user["login"].as_str() else { continue };
            let target = format!("{path}/memberships/{login}");
            let fields = json!({ "role": role });
            present.present.insert(name_of(login), Resource { target, fields });
        }
    }
    Ok(move |vendor: &mut Vendor| {
        let settings = settings.clone().into();
        vendor.update(&format!("organization/{name}"), &organization, &settings, |changed| {
            ("PATCH", path.clone(), changed)
        })?;
        // An organization has an owner at all times.
        for (login, role) in members {
            let target = format!("{path}/memberships/{login}");
            vendor.make(&present, &name_of(login), &json!({ "role": role }), ("PUT", &target))?;
        }
        let names: BTreeSet<_> = members.keys().map(|login| name_of(login)).collect();
        vendor.delete_others(&present, |_| false, |name| names.contains(name))
    })
}

/// Checks the repositories of an owner, and returns what makes them the declared ones.
fn check_owner<'a>(
    vendor: &mut Vendor,
    owner: &'a str,
    is_organization: bool,
    repositories: &'a Repositories,
) -> Result<impl FnOnce(&mut Vendor) -> Result<(), Stop> + use<'a>, Stop> {
    let (all, new) = if is_organization {
        (format!("api/orgs/{owner}/repos?per_page=100"), format!("api/orgs/{owner}/repos"))
    } else if vendor.get("api/user")?["login"].as_str().is_some_and(|it| it.to_lowercase() == owner)
    {
        ("api/user/repos?affiliation=owner&per_page=100".into(), "api/user/repos".into())
    } else {
        return Err(Stop::Failed(format!(
            "`{owner}` is neither in `github.organizations` nor the user of the token"
        )));
    };
    let mut present = Kind { name: "repository", present: BTreeMap::new() };
    for mut fields in vendor.list(&all, "")? {
        let name = fields["full_name"].as_str().unwrap_or_default().to_lowercase();
        let target = format!("api/repos/{name}");
        // The list has no `allow_squash_merge`, for example.
        let declared = repositories.get(&name).into_iter().flat_map(|(_, all)| all.keys());
        if declared.into_iter().any(|field| fields.get(field).is_none()) {
            fields = vendor.get(&target)?;
        }
        present.present.insert(name, Resource { target, fields });
    }
    let of_owner = repositories.iter().filter(move |(it, _)| it.split('/').next() == Some(owner));
    for (name, (_, settings)) in of_owner.clone() {
        let id = format!("repository/{name}");
        let Some(Resource { fields: now, .. }) = present.present.get(name) else {
            refuse_renamed(vendor, &id, &format!("api/repos/{name}"))?;
            continue;
        };
        let settings = Value::from((*settings).clone());
        if now["archived"] == true && settings["archived"] != false && !contains(now, &settings) {
            return Err(Stop::Failed(format!(
                "`{id}` is archived, so its settings can't change: declare `archived = false`"
            )));
        }
    }
    Ok(move |vendor: &mut Vendor| {
        vendor.delete_others(&present, |_| true, |name| repositories.contains_key(name))?;
        for (name, (declared_name, settings)) in of_owner {
            let (id, target) = (format!("repository/{name}"), format!("api/repos/{name}"));
            if let Some(Resource { fields: now, .. }) = present.present.get(name) {
                let settings = Value::from((*settings).clone());
                vendor.update(&id, now, &settings, |changed| ("PATCH", target, changed))?;
                continue;
            }
            // A new repository does not accept all settings.
            let mut all = (*settings).clone();
            let private = all.entry("private").or_insert(true.into()).clone();
            let all = Value::from(all);
            let short = declared_name.split('/').next_back();
            let body = json!({ "name": short, "private": private });
            vendor.change(added(&id, &all), ("POST", &new, body))?;
            vendor.send("PATCH", &target, all)?;
        }
        Ok(())
    })
}

/// Returns an error if the name of a repository leads to one with another name.
// r[provider.renamed]
fn refuse_renamed(vendor: &mut Vendor, id: &str, target: &str) -> Result<(), Stop> {
    // The answer can be a redirect: https://api.github.com/repositories/1
    let found = vendor.get(target)?;
    let Some((_, path)) = found["url"].as_str().and_then(|url| url.split_once(".com/")) else {
        return Ok(());
    };
    let now = vendor.get(&format!("api/{path}"))?;
    let name = now["full_name"].as_str().unwrap_or(path);
    Err(Stop::Failed(format!("`{id}` has now the name `{name}`: declare it so")))
}
