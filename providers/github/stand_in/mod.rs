//! GitHub, as the token of one user reaches it, served over its REST API.

use std::collections::BTreeMap;
use std::time::Duration;

use bytes::Bytes;
use http::{Method, StatusCode, header};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::providers::{Failures, Provider, Refusal, answer, bearer, body, empty, numbered, with};

/// The login of the organization in the GitHub account.
pub const OWNER: &str = "example";

/// GitHub, as the token of one user reaches it: each owner by login, with [`OWNER`], an
/// organization, among them.
#[derive(Debug)]
pub struct StandIn {
    pub token: String,
    pub user: String,
    pub owners: BTreeMap<String, Owner>,
    pub requests: Vec<(Method, String)>,
    /// What the token may do with a repository's variables.
    pub variables: Access,
    /// How often an archived repository was made writable.
    pub opened: usize,
    pub(crate) failures: Failures,
}

/// The access that a permission gives a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    None,
    Read,
    Write,
}

/// An owner of repositories on [`StandIn`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Owner {
    pub organization: Option<Value>,
    pub members: BTreeMap<String, String>,
    pub invitations: BTreeMap<String, String>,
    pub repositories: BTreeMap<String, Value>,
    /// The id of the repository that had each name before it was renamed.
    renamed: BTreeMap<String, Value>,
}

impl Owner {
    /// Returns the variable `LOCKET` of the repository `name`.
    pub fn mark(&self, name: &str) -> Option<&str> {
        self.repositories.get(name)?["variables"]["LOCKET"].as_str()
    }

    /// Adds the repository `name`, archived if `archived` is true.
    pub fn add(&mut self, name: &str, archived: bool) {
        let ids = (self.repositories.values()).filter_map(|it| it["id"].as_u64());
        let repository = json!({
            "id": ids.max().unwrap_or(0) + 1, "name": name, "private": false,
            "visibility": "public", "description": null, "has_issues": true,
            "has_projects": true, "has_wiki": true, "archived": archived, "variables": {},
        });
        self.repositories.insert(name.to_owned(), repository);
        self.renamed.remove(name);
    }

    /// Renames the repository `from` to `to`, to which its former name leads until another has that.
    pub fn rename(&mut self, from: &str, to: &str) {
        let mut repository = self.repositories.remove(from).expect("a repository");
        repository["name"] = json!(to);
        self.renamed
            .insert(from.to_owned(), repository["id"].clone());
        self.repositories.insert(to.to_owned(), repository);
    }
}

impl Default for StandIn {
    fn default() -> StandIn {
        let organization = json!({
            "login": OWNER, "id": 1, "name": "Example", "blog": "", "description": null,
            "has_organization_projects": true, "has_repository_projects": true,
            "members_can_create_repositories": true, "plan": { "name": "free" },
        });
        let owner = Owner {
            organization: Some(organization),
            ..Owner::default()
        };
        StandIn {
            token: "github-token".to_owned(),
            user: "user".to_owned(),
            owners: BTreeMap::from([(OWNER.to_owned(), owner)]),
            requests: Vec::new(),
            variables: Access::Write,
            opened: 0,
            failures: Failures::default(),
        }
    }
}

impl Provider for StandIn {
    fn names(&self) -> &'static [&'static str] {
        &["api.github.com"]
    }

    fn token(&self) -> String {
        self.token.clone()
    }

    fn failures(&self) -> &Failures {
        &self.failures
    }

    fn failures_mut(&mut self) -> &mut Failures {
        &mut self.failures
    }

    fn requests(&self) -> &[(Method, String)] {
        &self.requests
    }

    fn resources(&self) -> Vec<String> {
        let named = |kind: &str, names: &mut dyn Iterator<Item = &String>| {
            names
                .map(|name| format!("{kind} {name}"))
                .collect::<Vec<_>>()
        };
        let mut resources = Vec::new();
        for owner in self.owners.values() {
            resources.extend(named("repository", &mut owner.repositories.keys()));
            resources.extend(named("member", &mut owner.members.keys()));
            resources.extend(named("invitation", &mut owner.invitations.keys()));
        }
        resources.sort();
        resources
    }

    fn answer(&mut self, request: &http::Request<Bytes>, now: Duration) -> http::Response<Bytes> {
        if let Some(refusal) = self.failures.refusal(now) {
            return match refusal {
                Refusal::Limited { after, forbidden } => {
                    let message = "You have exceeded a secondary rate limit. Please wait a few \
                                   minutes before you try again.";
                    let status = match forbidden {
                        true => StatusCode::FORBIDDEN,
                        false => StatusCode::TOO_MANY_REQUESTS,
                    };
                    let limited = answer(status, &json!({ "message": message }));
                    with(
                        limited,
                        header::RETRY_AFTER,
                        &Refusal::seconds(after).to_string(),
                    )
                }
                Refusal::Unavailable => answer(
                    StatusCode::SERVICE_UNAVAILABLE,
                    &json!({ "message": "Service Unavailable" }),
                ),
            };
        }
        let path = request.uri().path().trim_start_matches('/').to_owned();
        let method = request.method().clone();
        self.requests.push((method.clone(), path.clone()));
        if bearer(request) != Some(self.token.as_str()) {
            let refused = json!({
                "message": "Bad credentials",
                "documentation_url": "https://docs.github.com/rest",
                "status": "401",
            });
            return answer(StatusCode::UNAUTHORIZED, &refused);
        }
        let segments: Vec<&str> = path.split('/').collect();
        let ok = |value: &Value| answer(StatusCode::OK, value);
        let (login, segments) = match segments.as_slice() {
            ["user", rest @ ..] => (self.user.clone(), [&["user"], rest].concat()),
            [kind, login, rest @ ..] => ((*login).to_owned(), [&[*kind], rest].concat()),
            _ => return missing(),
        };
        if segments == ["user"] {
            return ok(&json!({ "login": login, "type": "User" }));
        }
        if segments == ["repositories"] {
            return self.identified(&login);
        }
        let Some(owner) = self.owners.get_mut(&login) else {
            return missing();
        };
        if segments.first() == Some(&"orgs") && owner.organization.is_none() {
            return missing();
        }
        match (method, segments.as_slice()) {
            (Method::GET, ["users"]) => {
                let organization = owner.organization.is_some();
                let kind = if organization { "Organization" } else { "User" };
                ok(&json!({ "login": login, "type": kind }))
            }
            (Method::GET, ["orgs"]) => ok(&json!(owner.organization)),
            (Method::PATCH, ["orgs"]) => {
                let existing = owner.organization.as_mut().and_then(Value::as_object_mut);
                if let (Some(existing), Value::Object(fields)) = (existing, body(request)) {
                    existing.extend(fields);
                }
                ok(&json!(owner.organization))
            }
            (Method::GET, ["orgs", list @ ("members" | "invitations")]) => {
                let query = request.uri().query().unwrap_or_default();
                let items: Vec<Value> = match *list {
                    "members" => {
                        let asked = |role: &String| query.contains(&format!("role={role}"));
                        let members = owner.members.iter().filter(|(_, role)| asked(role));
                        let members = members.map(|(login, _)| json!({ "login": login }));
                        members.collect()
                    }
                    _ => {
                        let invited = owner.invitations.iter().map(|(login, role)| {
                            let role = if role == "member" {
                                "direct_member"
                            } else {
                                role
                            };
                            json!({ "login": login, "role": role })
                        });
                        invited.collect()
                    }
                };
                ok(&page(request, items))
            }
            (Method::GET, ["orgs" | "user", "repos"]) => {
                let repositories = owner.repositories.values();
                let repositories = repositories.map(|repository| whole(&login, repository));
                ok(&page(request, repositories.collect()))
            }
            (Method::GET, ["repos", _, "actions", "variables", _])
                if self.variables == Access::None =>
            {
                forbidden()
            }
            (Method::GET, ["repos", name, "actions", "variables", variable]) => {
                let repository = owner.repositories.get(*name);
                match repository.and_then(|it| it["variables"].get(*variable)) {
                    Some(value) => ok(&json!({ "name": variable, "value": value })),
                    None => missing(),
                }
            }
            (Method::POST, ["repos", name, "actions", "variables"]) => {
                let Some(repository) = owner.repositories.get_mut(*name) else {
                    return missing();
                };
                if repository["archived"] == json!(true) {
                    return read_only();
                }
                if self.variables != Access::Write {
                    return forbidden();
                }
                let body = body(request);
                let variable = body["name"].as_str().unwrap_or_default();
                if repository["variables"].get(variable).is_some() {
                    let message = json!({ "message": "Already exists - Variable already exists" });
                    return answer(StatusCode::CONFLICT, &message);
                }
                repository["variables"][variable] = body["value"].clone();
                answer(StatusCode::CREATED, &json!({}))
            }
            (Method::DELETE, ["repos", name]) => match owner.repositories.remove(*name) {
                Some(_) => empty(StatusCode::NO_CONTENT),
                None => missing(),
            },
            (Method::PUT, ["orgs", "memberships", user]) => {
                let role = body(request)["role"]
                    .as_str()
                    .unwrap_or("member")
                    .to_owned();
                let state = match owner.members.get_mut(*user) {
                    Some(current) => {
                        current.clone_from(&role);
                        "active"
                    }
                    None => {
                        owner.invitations.insert((*user).to_owned(), role.clone());
                        "pending"
                    }
                };
                ok(&json!({ "role": role, "state": state }))
            }
            (Method::DELETE, ["orgs", "memberships", user]) => {
                let removed = (owner.members.remove(*user)).or(owner.invitations.remove(*user));
                match removed {
                    Some(_) => empty(StatusCode::NO_CONTENT),
                    None => missing(),
                }
            }
            (Method::POST, ["orgs" | "user", "repos"]) => {
                let name = body(request)["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                if owner.repositories.contains_key(&name) {
                    let errors = json!([{ "resource": "Repository", "code": "custom", "field": "name",
                        "message": "name already exists on this account" }]);
                    let refused =
                        json!({ "message": "Repository creation failed.", "errors": errors });
                    return answer(StatusCode::UNPROCESSABLE_ENTITY, &refused);
                }
                owner.add(&name, false);
                let repository = (owner.repositories.get_mut(&name)).expect("the one just added");
                repository["private"] = json!(true);
                repository["visibility"] = json!("private");
                answer(StatusCode::CREATED, repository)
            }
            (Method::GET, ["repos", name]) => {
                match (owner.repositories.get(*name), owner.renamed.get(*name)) {
                    (Some(repository), _) => ok(&whole(&login, repository)),
                    (None, Some(id)) => {
                        let url = format!("https://api.github.com/repositories/{id}");
                        let moved = json!({ "message": "Moved Permanently", "url": url });
                        let moved = answer(StatusCode::MOVED_PERMANENTLY, &moved);
                        with(moved, header::LOCATION, &url)
                    }
                    (None, None) => missing(),
                }
            }
            (Method::PATCH, ["repos", name]) => {
                let Some(repository) = owner.repositories.get_mut(*name) else {
                    return missing();
                };
                let Value::Object(fields) = body(request) else {
                    return missing();
                };
                let frozen = repository["archived"] == json!(true);
                if frozen && fields.keys().any(|field| field != "archived") {
                    return read_only();
                }
                if let Some(visibility) = fields.get("visibility") {
                    if repository["visibility"] == *visibility {
                        let message = format!("Visibility is already {visibility}");
                        return answer(
                            StatusCode::UNPROCESSABLE_ENTITY,
                            &json!({ "message": message }),
                        );
                    }
                    repository["private"] = json!(visibility != "public");
                }
                if frozen && fields.get("archived") == Some(&json!(false)) {
                    self.opened += 1;
                }
                if let Some(existing) = repository.as_object_mut() {
                    existing.extend(fields);
                }
                ok(repository)
            }
            _ => missing(),
        }
    }
}

fn forbidden() -> http::Response<Bytes> {
    let message = json!({ "message": "Resource not accessible by personal access token" });
    answer(StatusCode::FORBIDDEN, &message)
}

fn read_only() -> http::Response<Bytes> {
    let message = json!({ "message": "Repository was archived so is read-only." });
    answer(StatusCode::FORBIDDEN, &message)
}

/// Returns the page of `items` that `request` asks for.
fn page(request: &http::Request<Bytes>, items: Vec<Value>) -> Value {
    let page = numbered(request, "page").unwrap_or(1);
    let size = numbered(request, "per_page").unwrap_or(30);
    let items = items.into_iter().skip((page - 1) * size).take(size);
    Value::Array(items.collect())
}

/// Returns `repository` of `login` as GitHub shows it: with its full name, and without its variables.
fn whole(login: &str, repository: &Value) -> Value {
    let mut whole = repository.clone();
    if let Some(fields) = whole.as_object_mut() {
        fields.remove("variables");
    }
    let name = repository["name"].as_str().unwrap_or_default();
    whole["full_name"] = json!(format!("{login}/{name}"));
    whole
}

fn missing() -> http::Response<Bytes> {
    answer(StatusCode::NOT_FOUND, &json!({ "message": "Not Found" }))
}

impl StandIn {
    /// Returns the answer to a request for the repository with this `id`.
    fn identified(&self, id: &str) -> http::Response<Bytes> {
        let mut repositories = self.owners.iter().flat_map(|(login, owner)| {
            let repositories = owner.repositories.values();
            repositories.map(move |repository| (login, repository))
        });
        let id = id.parse::<u64>().ok();
        match repositories.find(|(_, repository)| repository["id"].as_u64() == id) {
            Some((login, repository)) => answer(StatusCode::OK, &whole(login, repository)),
            None => missing(),
        }
    }

    /// Returns the organization [`OWNER`].
    pub fn owner(&mut self) -> &mut Owner {
        self.owners.entry(OWNER.to_owned()).or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::request;

    #[test]
    fn a_users_repositories_are_the_tokens_users() {
        let mut github = StandIn::default();
        github.owners.insert("user".to_owned(), Owner::default());
        let mut sent = |method: Method, path: &str, body: &Value| {
            let request = request(
                method,
                &format!("https://api.github.com{path}"),
                &github.token,
                body,
            );
            let response = github.answer(&request, Duration::ZERO);
            let body: Value = serde_json::from_slice(response.body()).expect("JSON");
            (response.status(), body)
        };
        let created = sent(Method::POST, "/user/repos", &json!({ "name": "notes" }));
        assert_eq!(created.0, StatusCode::CREATED);
        let named = |login: &str| format!("/repos/{login}/notes");
        let mine = sent(Method::GET, &named("user"), &Value::Null).0;
        let theirs = sent(Method::GET, &named("example"), &Value::Null).0;
        assert_eq!([mine, theirs], [StatusCode::OK, StatusCode::NOT_FOUND]);
        let kind = |login: &str| format!("/users/{login}");
        let user = sent(Method::GET, &kind("user"), &Value::Null).1;
        let organization = sent(Method::GET, &kind("example"), &Value::Null).1;
        let kinds = [user["type"].clone(), organization["type"].clone()];
        assert_eq!(kinds, [json!("User"), json!("Organization")]);
        let (status, _) = sent(Method::GET, "/orgs/user", &Value::Null);
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
