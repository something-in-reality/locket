//! The provider of organizations, their members, and repositories at
//! [GitHub](https://docs.github.com/en/rest).

use std::collections::{BTreeMap, BTreeSet};

use locket_provider::{Kind, Resource, Stop, Vendor, contains};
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

/// Makes the organizations and repositories the declared ones.
///
/// # Errors
///
/// Returns why it can't continue.
pub fn provide(declared: &Declared, vendor: &mut Vendor) -> Result<(), Stop> {
    let Declared { organizations, repositories } = declared;
    for (name, Organization { settings, members }) in organizations {
        let path = format!("api/orgs/{name}");
        let present = vendor.get(&path)?;
        if present["login"].is_null() {
            return Err(Stop::Failed(format!("the token does not reach `{name}` at GitHub")));
        }
        let settings = settings.clone().into();
        vendor.update(&format!("organization/{name}"), &present, &settings, |changed| {
            ("PATCH", path.clone(), changed)
        })?;
        apply_members(vendor, name, &path, members)?;
    }
    let lower = str::to_lowercase;
    let organizations: BTreeSet<_> = organizations.keys().map(|name| lower(name)).collect();
    let repositories: BTreeMap<_, _> =
        repositories.iter().map(|(name, settings)| (lower(name), (name, settings))).collect();
    let owners = repositories.keys().filter_map(|name| name.split('/').next());
    for owner in owners.chain(organizations.iter().map(String::as_str)).collect::<BTreeSet<_>>() {
        let (all, new) = if organizations.contains(owner) {
            (format!("api/orgs/{owner}/repos?per_page=100"), format!("api/orgs/{owner}/repos"))
        } else if vendor.get("api/user")?["login"].as_str().is_some_and(|user| lower(user) == owner)
        {
            ("api/user/repos?affiliation=owner&per_page=100".into(), "api/user/repos".into())
        } else {
            return Err(Stop::Failed(format!(
                "`{owner}` is neither in `github.organizations` nor the user of the token"
            )));
        };
        let mut present = BTreeMap::new();
        for mut fields in vendor.list(&all, "")? {
            let name = lower(fields["full_name"].as_str().unwrap_or_default());
            let target = format!("api/repos/{name}");
            if repositories.contains_key(&name) {
                fields = vendor.get(&target)?;
            }
            present.insert(name, Resource { target, fields });
        }
        let present = Kind { name: "repository", present };
        vendor.delete_others(&present, true, |name| repositories.contains_key(name))?;
        let of_owner = repositories.iter().filter(|(it, _)| it.split('/').next() == Some(owner));
        for (name, (declared_name, settings)) in of_owner {
            let (id, target) = (format!("repository/{name}"), format!("api/repos/{name}"));
            let mut settings = (*settings).clone();
            let Some(Resource { fields: now, .. }) = present.present.get(name) else {
                refuse_renamed(vendor, &id, &target)?;
                // A new repository does not accept all settings.
                let private = settings.get("private").cloned().unwrap_or(true.into());
                let short = declared_name.split('/').next_back();
                let body = json!({ "name": short, "private": private });
                vendor.change(format!("+ {id}"), ("POST", &new, body))?;
                if !settings.is_empty() {
                    vendor.send("PATCH", &target, settings.into())?;
                }
                continue;
            };
            let declared = Value::from(settings.clone());
            // The settings of an archived repository are read-only.
            if now["archived"] == true && !contains(now, &declared) {
                vendor.send("PATCH", &target, json!({ "archived": false }))?;
                settings.entry("archived").or_insert(true.into());
            }
            vendor.update(&id, now, &declared, |_| ("PATCH", target, settings.into()))?;
        }
    }
    Ok(())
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

/// Makes the members of an organization, and those who are invited, the declared ones.
fn apply_members(
    vendor: &mut Vendor,
    organization: &str,
    path: &str,
    declared: &BTreeMap<String, Role>,
) -> Result<(), Stop> {
    let name_of = |login: &str| format!("{organization}/{}", login.to_lowercase());
    let mut members = Kind { name: "member", present: BTreeMap::new() };
    let lists = [("members?role=admin", "admin"), ("members?role=member", "member")];
    for (list, role) in lists.into_iter().chain([("invitations?role=all", "member")]) {
        for user in vendor.list(&format!("{path}/{list}&per_page=100"), "")? {
            // One who is invited has a role, which is `admin` or `direct_member`.
            let role = if user["role"] == "admin" { "admin" } else { role };
            // One who is invited by email has no name.
            let Some(login) = user["login"].as_str() else { continue };
            let target = format!("{path}/memberships/{login}");
            let fields = json!({ "role": role });
            members.present.insert(name_of(login), Resource { target, fields });
        }
    }
    // An organization has an owner at all times.
    for (login, role) in declared {
        let target = format!("{path}/memberships/{login}");
        vendor.make(&members, &name_of(login), &json!({ "role": role }), ("PUT", &target))?;
    }
    let names: BTreeSet<_> = declared.keys().map(|login| name_of(login)).collect();
    vendor.delete_others(&members, false, |name| names.contains(name)).map(drop)
}
