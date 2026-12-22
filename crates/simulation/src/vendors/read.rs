//! Vendors' accounts as they were read ([`Read`]), entered into the stand-ins.
//!
//! Each stand-in takes what its API answers to the requests that a provider plans from: a page of
//! a listing adds its items, and the answer for one resource adds that resource. An account then
//! contains what was read of it, and nothing else.

use std::collections::{BTreeMap, BTreeSet};

use http::{StatusCode, Uri};
use schema::Name;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Cloudflare, Github, Google, Owner, Zone, last};

/// A vendor's response to a `GET` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Read {
    /// The URI that was requested.
    pub uri: String,
    /// The status of the response.
    pub status: u16,
    /// The body of the response, the vendor's JSON.
    pub body: Vec<u8>,
}

impl Read {
    /// Returns the response with the status `status` and the body `body` to a request for `uri`.
    /// The body has no credential: GitHub's `temp_clone_token`, with which a private repository is
    /// cloned, is left out.
    #[must_use]
    pub fn new(uri: String, status: StatusCode, body: &[u8]) -> Read {
        let body = match serde_json::from_slice(body) {
            Ok(mut json) => {
                without(&mut json, CLONE_TOKEN);
                json.to_string().into_bytes()
            }
            Err(_) => Vec::new(),
        };
        Read {
            uri,
            status: status.as_u16(),
            body,
        }
    }
}

/// The field of a repository in GitHub's API that holds a token to clone it.
const CLONE_TOKEN: &str = "temp_clone_token";

/// Removes the field `field` from `value`, and from each value in it.
fn without(value: &mut Value, field: &str) {
    match value {
        Value::Object(fields) => {
            fields.remove(field);
            fields.values_mut().for_each(|value| without(value, field));
        }
        Value::Array(items) => items.iter_mut().for_each(|item| without(item, field)),
        _ => {}
    }
}

/// Returns the items of the array `value`: none if it is not one.
fn items(value: &Value) -> impl Iterator<Item = Value> {
    value.as_array().cloned().unwrap_or_default().into_iter()
}

/// Returns the text of the field `field` of `value`: the empty string if it has none.
fn text(value: &Value, field: &str) -> String {
    value[field].as_str().unwrap_or_default().to_owned()
}

/// Returns each of `items` by its `name`.
fn named(items: impl Iterator<Item = Value>) -> impl Iterator<Item = (String, Value)> {
    items.map(|item| (text(&item, "name"), item))
}

impl Cloudflare {
    /// Returns the zone with the id `id`, added without a name if the account does not have it.
    fn entry(&mut self, id: &str) -> &mut Zone {
        let zone = self.zones.entry(id.to_owned());
        zone.or_insert_with(|| Zone::new(""))
    }

    /// Returns an account that accepts `token` and contains nothing.
    fn empty(token: String) -> Cloudflare {
        Cloudflare {
            token,
            zones: BTreeMap::new(),
            ..Cloudflare::default()
        }
    }

    /// Adds the zone `name`, with nothing in it, unless the account has it.
    pub(crate) fn open(&mut self, name: &str) {
        if self.zones.values().all(|zone| zone.name != name) {
            self.zones.insert(name.to_owned(), Zone::new(name));
        }
    }

    /// Adds what `body` contains, the API's response for `path`. Returns whether the account
    /// models it.
    fn enter(&mut self, path: &[&str], body: &Value) -> bool {
        let result = &body["result"];
        match path {
            ["client", "v4", "zones"] => {
                for found in items(result) {
                    self.entry(&text(&found, "id")).name = text(&found, "name");
                }
            }
            ["client", "v4", "zones", id, "settings"] => {
                let settings = items(result);
                let settings =
                    settings.map(|setting| (text(&setting, "id"), setting["value"].clone()));
                self.entry(id).settings.extend(settings);
            }
            ["client", "v4", "zones", id, "settings", setting] => {
                let value = result["value"].clone();
                self.entry(id).settings.insert((*setting).to_owned(), value);
            }
            ["client", "v4", "zones", id, "bot_management"] => {
                self.entry(id).bot_management = result.clone();
            }
            ["client", "v4", "zones", id, "dns_records"] => {
                for mut record in items(result) {
                    record["zone_id"] = json!(id);
                    self.records.retain(|known| known["id"] != record["id"]);
                    self.records.push(record);
                }
            }
            _ => return false,
        }
        true
    }
}

impl Github {
    /// Returns GitHub as `token` reaches it, with no owner.
    fn empty(token: String) -> Github {
        Github {
            token,
            user: String::new(),
            owners: BTreeMap::new(),
            ..Github::default()
        }
    }

    /// Adds the organization `login`, with nothing in it, unless GitHub has an owner of that login.
    pub(crate) fn open(&mut self, login: &str) {
        self.owners
            .entry(login.to_owned())
            .or_insert_with(|| Owner {
                organization: Some(json!({ "login": login })),
                ..Owner::default()
            });
    }

    /// Adds what `body` contains, the API's response for `path` with the query `query`. Returns
    /// whether the account models it.
    fn enter(&mut self, path: &[&str], query: &str, body: &Value) -> bool {
        if *path == ["user"] {
            self.user = text(body, "login");
        }
        let (login, path) = match path {
            ["user", rest @ ..] => (self.user.clone(), [&["user"], rest].concat()),
            [kind, login, rest @ ..] => ((*login).to_owned(), [&[*kind], rest].concat()),
            _ => return false,
        };
        let owner = self.owners.entry(login).or_default();
        match path.as_slice() {
            ["user"] => {}
            ["users"] => {
                if body["type"] == "Organization" {
                    owner.organization.get_or_insert_with(|| json!({}));
                }
            }
            ["orgs"] => owner.organization = Some(body.clone()),
            ["orgs", "members"] => {
                let role = url::form_urlencoded::parse(query.as_bytes());
                let role = role.into_owned().find(|(key, _)| key == "role");
                let role = role.map(|(_, role)| role).unwrap_or_default();
                let members = items(body).map(|member| (text(&member, "login"), role.clone()));
                owner.members.extend(members);
            }
            ["orgs", "memberships", user] => {
                let roles = match body["state"] == "active" {
                    true => &mut owner.members,
                    false => &mut owner.invitations,
                };
                roles.insert((*user).to_owned(), text(body, "role"));
            }
            ["orgs" | "user", "repos"] => owner.repositories.extend(named(items(body))),
            ["repos", name] => {
                owner.repositories.insert((*name).to_owned(), body.clone());
            }
            _ => return false,
        }
        true
    }
}

impl Google {
    /// Returns a project that accepts the access tokens of the service account whose key is `key`,
    /// in the format Google writes, and contains nothing.
    fn empty(key: &str) -> Google {
        Google {
            account: serde_json::from_str(key).unwrap_or_default(),
            ..Google::default()
        }
    }

    /// Makes this the project `project`, which it is already if anything was read of it.
    pub(crate) fn open(&mut self, project: &str) {
        project.clone_into(&mut self.project);
    }

    /// Adds what `body` contains, the response of the API `host` for `path`. Returns whether the
    /// project models it.
    fn enter(&mut self, host: &str, path: &[&str], body: &Value) -> bool {
        let compute = &mut self.compute;
        match (host, path) {
            ("compute", ["compute", "v1", "projects", project, path @ ..]) => {
                (*project).clone_into(&mut self.project);
                match path {
                    ["aggregated", collection] => {
                        let scopes = body["items"].as_object().into_iter().flatten();
                        let found = scopes.flat_map(|(_, scope)| items(&scope[*collection]));
                        let resources = compute.entry((*collection).to_owned()).or_default();
                        resources.extend(named(found));
                    }
                    ["global", collection] => {
                        let resources = compute.entry((*collection).to_owned()).or_default();
                        resources.extend(named(items(&body["items"])));
                    }
                    ["global", collection, name] | [_, _, collection, name] => {
                        let resources = compute.entry((*collection).to_owned()).or_default();
                        resources.insert((*name).to_owned(), body.clone());
                    }
                    _ => return false,
                }
            }
            ("cloudresourcemanager", ["v3", "projects", project]) => {
                (*project).clone_into(&mut self.project);
                last(&text(body, "name")).clone_into(&mut self.number);
            }
            ("storage", ["storage", "v1", "b"]) => {
                self.buckets.extend(named(items(&body["items"])));
            }
            ("storage", ["storage", "v1", "b", bucket, "iam"]) => {
                self.iam.insert((*bucket).to_owned(), body.clone());
            }
            (
                "iam",
                [
                    "v1",
                    "projects",
                    project,
                    "locations",
                    "global",
                    POOLS,
                    pool,
                    rest @ ..,
                ],
            ) => {
                (*project).clone_into(&mut self.project);
                match rest {
                    [] => {
                        self.pools.insert((*pool).to_owned(), body.clone());
                    }
                    ["providers"] => {
                        let providers = items(&body["workloadIdentityPoolProviders"]);
                        let providers = named(providers).map(|(name, provider)| {
                            (((*pool).to_owned(), last(&name).to_owned()), provider)
                        });
                        self.providers.extend(providers);
                    }
                    _ => return false,
                }
            }
            _ => return false,
        }
        true
    }
}

/// The collection of a project's workload identity pools.
const POOLS: &str = "workloadIdentityPools";

/// Returns the stand-in of each vendor, which accepts the vendor's token in `tokens` and contains
/// what `reads` read of the vendor's accounts, in order; and each URI, without its query, whose
/// response the stand-ins do not model. A response that is not a success adds nothing.
pub(crate) fn entered(
    tokens: &BTreeMap<Name, String>,
    reads: &[Read],
) -> ((Cloudflare, Github, Google), BTreeSet<String>) {
    let token = |vendor: &str| {
        let token = tokens.iter().find(|(name, _)| name.as_str() == vendor);
        token.map(|(_, token)| token.clone()).unwrap_or_default()
    };
    let mut cloudflare = Cloudflare::empty(token("cloudflare"));
    let mut github = Github::empty(token("github"));
    let mut google = Google::empty(&token("google-cloud"));
    let mut unmodelled = BTreeSet::new();
    for read in reads
        .iter()
        .filter(|read| (200..300).contains(&read.status))
    {
        let Ok(uri) = read.uri.parse::<Uri>() else {
            unmodelled.insert(read.uri.clone());
            continue;
        };
        let body = serde_json::from_slice(&read.body).unwrap_or_default();
        let host = uri.host().unwrap_or_default();
        let path: Vec<&str> = uri.path().trim_matches('/').split('/').collect();
        let modelled = match host {
            "api.cloudflare.com" => cloudflare.enter(&path, &body),
            "api.github.com" => github.enter(&path, uri.query().unwrap_or_default(), &body),
            host => match host.strip_suffix(".googleapis.com") {
                Some(api) => google.enter(api, &path, &body),
                None => false,
            },
        };
        if !modelled {
            unmodelled.insert(format!("https://{host}{}", uri.path()));
        }
    }
    ((cloudflare, github, google), unmodelled)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use bytes::Bytes;
    use http::{Method, header};

    use super::*;
    use crate::vendors::{Failing, ServiceAccount, Vendor as _};

    /// Returns what `answer` answers to a `GET` request for `uri` that carries `token`.
    fn read(
        uri: &str,
        token: &str,
        answer: impl FnOnce(&http::Request<Bytes>) -> http::Response<Bytes>,
    ) -> Read {
        let request = http::Request::builder()
            .method(Method::GET)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Bytes::new())
            .expect("a request");
        let response = answer(&request);
        Read::new(uri.to_owned(), response.status(), response.body())
    }

    /// Returns the tokens of the stand-ins.
    fn tokens() -> BTreeMap<Name, String> {
        let (cloudflare, github) = (Cloudflare::default(), Github::default());
        let google = json!(ServiceAccount::default()).to_string();
        BTreeMap::from([
            (Name::from_static("cloudflare"), cloudflare.token),
            (Name::from_static("github"), github.token),
            (Name::from_static("google-cloud"), google),
        ])
    }

    #[test]
    fn a_cloudflare_account_contains_each_page_read_of_it() {
        let mut cloudflare = Cloudflare::default();
        let zone = cloudflare.zone("example.org").expect("the zone");
        zone.settings.insert("ssl".to_owned(), json!("strict"));
        zone.bot_management = json!({ "fight_mode": true });
        for host in 1..=5 {
            cloudflare.add("A", &format!("h{host}.example.org"), "192.0.2.1", None);
        }
        cloudflare.fail(Failing {
            page: 2,
            ..Failing::default()
        });
        let paths = [
            "zones?name=example.org",
            "zones/z1/settings?page=1",
            "zones/z1/bot_management",
            "zones/z1/dns_records?page=1",
            "zones/z1/dns_records?page=2",
            "zones/z1/dns_records?page=3",
            "zones/z1/settings/none",
        ];
        let reads = paths.map(|path| {
            let uri = format!("https://api.cloudflare.com/client/v4/{path}");
            let token = cloudflare.token.clone();
            read(&uri, &token, |request| {
                cloudflare.answer(request, Duration::ZERO)
            })
        });
        let ((entered, _, _), unmodelled) = entered(&tokens(), &reads);
        assert_eq!(entered.contents(), cloudflare.contents());
        assert_eq!(unmodelled, BTreeSet::new());
    }

    #[test]
    fn github_contains_each_owner_read_of_it() {
        let mut github = Github::default();
        github.owner().add("site", false);
        let members = [("ada", "admin"), ("bob", "member")];
        let members = members.map(|(login, role)| (login.to_owned(), role.to_owned()));
        github.owner().members.extend(members);
        let invited = ("cyd".to_owned(), "member".to_owned());
        github.owner().invitations.extend([invited]);
        let user = github.owners.entry("operator".to_owned()).or_default();
        user.add("notes", true);
        let paths = [
            "users/example",
            "orgs/example",
            "orgs/example/members?role=admin",
            "orgs/example/members?role=member",
            "orgs/example/memberships/cyd",
            "orgs/example/repos?type=all",
            "users/operator",
            "user",
            "user/repos?affiliation=owner",
        ];
        let reads = paths.map(|path| {
            let uri = format!("https://api.github.com/{path}");
            let token = github.token.clone();
            read(&uri, &token, |request| {
                github.answer(request, Duration::ZERO)
            })
        });
        let ((_, entered, _), unmodelled) = entered(&tokens(), &reads);
        assert_eq!(
            (entered.contents(), entered.user),
            (github.contents(), github.user)
        );
        assert_eq!(unmodelled, BTreeSet::new());
    }

    #[test]
    fn a_google_project_contains_each_resource_read_of_it() {
        let mut google = Google {
            project: "other".to_owned(),
            number: "42".to_owned(),
            ..Google::default()
        };
        let zone = "https://www.googleapis.com/compute/v1/projects/other/zones/z";
        let resources = [
            ("instances", json!({ "name": "web", "zone": zone })),
            (
                "disks",
                json!({ "name": "web", "zone": zone, "sizeGb": "20" }),
            ),
            ("networks", json!({ "name": "home" })),
        ];
        for (collection, resource) in resources {
            let resources = google.compute.entry(collection.to_owned()).or_default();
            resources.extend(named([resource].into_iter()));
        }
        google
            .buckets
            .extend(named([json!({ "name": "bodies" })].into_iter()));
        let policy =
            json!({ "bindings": [{ "role": "roles/storage.objectAdmin", "members": [] }] });
        google.iam.insert("bodies".to_owned(), policy);
        let pools = "projects/42/locations/global/workloadIdentityPools";
        let pool = json!({ "name": format!("{pools}/p"), "state": "ACTIVE" });
        google.pools.insert("p".to_owned(), pool);
        let provider = json!({ "name": format!("{pools}/p/providers/w"), "state": "DELETED" });
        let writer = ("p".to_owned(), "w".to_owned());
        google.providers.insert(writer, provider);
        google
            .tokens
            .insert("issued".to_owned(), google.principal());
        let pools = "iam.googleapis.com/v1/projects/other/locations/global/workloadIdentityPools";
        let paths = [
            "compute.googleapis.com/compute/v1/projects/other/aggregated/instances".to_owned(),
            "compute.googleapis.com/compute/v1/projects/other/aggregated/disks".to_owned(),
            "compute.googleapis.com/compute/v1/projects/other/global/networks".to_owned(),
            "cloudresourcemanager.googleapis.com/v3/projects/other".to_owned(),
            "storage.googleapis.com/storage/v1/b?project=other".to_owned(),
            "storage.googleapis.com/storage/v1/b/bodies/iam".to_owned(),
            format!("{pools}/p"),
            format!("{pools}/p/providers?showDeleted=true"),
        ];
        let reads = paths.map(|path| {
            read(&format!("https://{path}"), "issued", |request| {
                google.answer(request, Duration::ZERO)
            })
        });
        let ((_, _, entered), unmodelled) = entered(&tokens(), &reads);
        assert_eq!(entered.contents(), google.contents());
        let named = |google: &Google| (google.project.clone(), google.number.clone());
        assert_eq!(named(&entered), named(&google));
        assert_eq!(unmodelled, BTreeSet::new());
    }

    #[test]
    fn a_response_is_read_without_the_token_that_clones_a_repository() {
        let body = json!([{ "name": "site", "temp_clone_token": "secret" }]).to_string();
        let uri = "https://api.github.com/orgs/example/repos".to_owned();
        let read = Read::new(uri, StatusCode::OK, body.as_bytes());
        assert_eq!(
            read.body,
            json!([{ "name": "site" }]).to_string().as_bytes()
        );
    }

    #[test]
    fn a_response_the_stand_ins_do_not_model_is_returned_by_its_uri() {
        let read = |uri: &str, status: u16| {
            let status = StatusCode::from_u16(status).expect("a status");
            Read::new(uri.to_owned(), status, b"{}")
        };
        let reads = [
            read(
                "https://api.cloudflare.com/client/v4/zones/z1/rulesets?page=1",
                200,
            ),
            read(
                "https://api.cloudflare.com/client/v4/zones/z1/rulesets",
                404,
            ),
            read("https://api.example.org/things", 200),
        ];
        let (_, unmodelled) = entered(&tokens(), &reads);
        let expected = [
            "https://api.cloudflare.com/client/v4/zones/z1/rulesets",
            "https://api.example.org/things",
        ];
        assert_eq!(unmodelled, expected.map(str::to_owned).into());
    }
}
