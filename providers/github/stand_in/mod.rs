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
    pub(crate) failures: Failures,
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
    /// Adds the repository `name`, archived if `archived` is true.
    pub fn add(&mut self, name: &str, archived: bool) {
        let ids = (self.repositories.values()).filter_map(|it| it["id"].as_u64());
        let repository = json!({
            "id": ids.max().unwrap_or(0) + 1, "name": name, "private": false,
            "visibility": "public", "description": null, "has_issues": true,
            "has_projects": true, "has_wiki": true, "archived": archived,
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
        let query: BTreeMap<String, String> =
            url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
                .into_owned()
                .collect();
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
        let listed = |items: Vec<Value>| listed(&self.failures, request, items);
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
            (Method::GET, ["orgs", "members"]) => {
                let role = query.get("role").cloned().unwrap_or_default();
                let members = (owner.members.iter())
                    .filter(|(_, current)| **current == role)
                    .map(|(login, _)| json!({ "login": login, "type": "User" }));
                listed(members.collect())
            }
            (Method::GET, ["orgs", "memberships", user]) => {
                let active = owner.members.get(*user).map(|role| (role, "active"));
                let pending = owner.invitations.get(*user).map(|role| (role, "pending"));
                match active.or(pending) {
                    Some((role, state)) => ok(&json!({ "role": role, "state": state })),
                    None => missing(),
                }
            }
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
            (Method::GET, ["orgs" | "user", "repos"]) => {
                listed(owner.repositories.values().cloned().collect())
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
            (Method::DELETE, ["repos", name]) => match owner.repositories.remove(*name) {
                Some(_) => empty(StatusCode::NO_CONTENT),
                None => missing(),
            },
            (Method::PATCH, ["repos", name]) => {
                let Some(repository) = owner.repositories.get_mut(*name) else {
                    return missing();
                };
                let Value::Object(fields) = body(request) else {
                    return missing();
                };
                let frozen = repository["archived"] == json!(true);
                if frozen && fields.keys().any(|field| field != "archived") {
                    let read_only =
                        json!({ "message": "Repository was archived so is read-only." });
                    return answer(StatusCode::FORBIDDEN, &read_only);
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
                if let Some(existing) = repository.as_object_mut() {
                    existing.extend(fields);
                }
                ok(repository)
            }
            _ => missing(),
        }
    }
}

/// Returns `repository` of `login` with its full name.
fn whole(login: &str, repository: &Value) -> Value {
    let mut whole = repository.clone();
    let name = repository["name"].as_str().unwrap_or_default();
    whole["full_name"] = json!(format!("{login}/{name}"));
    whole
}

fn missing() -> http::Response<Bytes> {
    answer(StatusCode::NOT_FOUND, &json!({ "message": "Not Found" }))
}

fn listed(
    failures: &Failures,
    request: &http::Request<Bytes>,
    items: Vec<Value>,
) -> http::Response<Bytes> {
    let size = failures.size();
    let number = numbered(request, "page").unwrap_or(1).max(1);
    let (items, next) = failures.page(items, (number - 1).saturating_mul(size));
    let listed = answer(StatusCode::OK, &json!(items));
    if next.is_none() {
        return listed;
    }
    let mut url = url::Url::parse(&request.uri().to_string()).expect("a request's URI");
    let query: Vec<(String, String)> = (url.query_pairs().into_owned())
        .filter(|(key, _)| key != "page")
        .collect();
    url.query_pairs_mut()
        .clear()
        .extend_pairs(query)
        .append_pair("page", &(number + 1).to_string());
    with(listed, header::LINK, &format!("<{url}>; rel=\"next\""))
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
        let named = |(_, listed): (StatusCode, Value)| listed[0]["name"].clone();
        let mine = sent(Method::GET, "/user/repos", &Value::Null);
        let theirs = sent(Method::GET, "/orgs/example/repos", &Value::Null);
        assert_eq!([named(mine), named(theirs)], [json!("notes"), Value::Null]);
        let kind = |login: &str| format!("/users/{login}");
        let user = sent(Method::GET, &kind("user"), &Value::Null).1;
        let organization = sent(Method::GET, &kind("example"), &Value::Null).1;
        let kinds = [user["type"].clone(), organization["type"].clone()];
        assert_eq!(kinds, [json!("User"), json!("Organization")]);
        let (status, _) = sent(Method::GET, "/orgs/user", &Value::Null);
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
