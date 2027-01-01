//! A server in memory with the parts of the APIs of Cloudflare, GitHub and Google Cloud that the
//! providers use, as their documentation describes them.

use std::{
    collections::{BTreeMap, BTreeSet},
    future::pending,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};

use bytes::Bytes;
use http::{HeaderValue, Request, Response, header};
use http_body_util::{BodyExt as _, Full};
use jiff::Timestamp;
use locket_core::{Command, Output};
use locket_runtime::{Body, Outside};
use rand::{RngExt, rngs::StdRng, seq::IndexedRandom};
use serde_json::{Value, json};
use tokio::time::Instant;

/// The token of each account.
pub(super) const TOKEN: &str = "the token";

const ZONES: &str = "client/v4/zones";
const PROJECT: &str = "compute/v1/projects/example";

#[derive(Clone, Default)]
pub(super) struct Server(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    /// The resources by their paths.
    resources: BTreeMap<String, Value>,
    /// Whether Compute Engine still makes a change.
    is_busy: bool,
    /// The paths of the requests since the last look.
    asked: Vec<String>,
    /// Decides which requests fail.
    faults: Option<StdRng>,
    /// The new paths of the renamed repositories, by the old ones.
    moved: BTreeMap<String, String>,
    /// A zone or region of Google Cloud that does not answer.
    unreachable: Option<&'static str>,
    /// The end of a path that gets no answer.
    silent: Option<&'static str>,
    /// The end of a limit of the rate.
    limited: Option<Instant>,
}

/// The status and the body of an answer.
type Answer = (u16, Value);

impl Outside for Server {
    async fn send(&self, request: Request<Body>) -> io::Result<Response<Body>> {
        let (head, body) = request.into_parts();
        let body = body.collect().await?.to_bytes();
        assert_eq!(head.headers["authorization"], format!("Bearer {TOKEN}"));
        assert_eq!(head.headers["content-length"], body.len().to_string());
        // GitHub refuses a request without this header:
        // https://docs.github.com/en/rest/using-the-rest-api/troubleshooting-the-rest-api
        assert!(head.headers.contains_key("user-agent"));
        let body = serde_json::from_slice(&body).unwrap_or(Value::Null);
        assert!(head.method != "GET" || body.is_null());

        let silent = self.0.lock().unwrap().silent;
        if silent.is_some_and(|end| head.uri.path().ends_with(end)) {
            pending::<()>().await;
        }
        let state = &mut *self.0.lock().unwrap();
        let is_limited = state.limited.is_some_and(|end| Instant::now() < end);
        let usual = if is_limited { 1 } else { 9 };
        let fault = state.faults.as_mut().map_or(usual, |random| random.random_range(0..40));
        let (status, answer) = match fault {
            0 => (503, json!("unavailable")),
            // https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api
            1 => (403, json!({ "message": "You have exceeded a secondary rate limit" })),
            // https://developers.cloudflare.com/fundamentals/api/reference/limits/
            2 => (429, json!({ "success": false })),
            _ => {
                let query = head.uri.query().unwrap_or_default();
                let path = head.uri.path().trim_start_matches('/');
                state.asked.push(path.to_owned());
                let answer = match head.uri.host().unwrap() {
                    "api.cloudflare.com" => state.cloudflare(head.method.as_str(), path, body),
                    "api.github.com" => state.github(head.method.as_str(), path, query, body),
                    "compute.googleapis.com" => {
                        state.compute(head.method.as_str(), path, query, body)
                    }
                    _ => state.storage(head.method.as_str(), path, body),
                };
                if fault == 3 {
                    return Err(io::ErrorKind::ConnectionReset.into());
                }
                answer
            }
        };
        let text = if answer.is_null() { String::new() } else { answer.to_string() };
        let body = Full::new(Bytes::from(text)).map_err(|never| match never {});
        let mut response = Response::new(Body::new(body));
        *response.status_mut() = status.try_into().unwrap();
        if matches!(fault, 1 | 2) {
            response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        Ok(response)
    }

    fn run(&self, _: Command) -> impl Future<Output = Output> + Send {
        pending()
    }

    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn seed(&self) -> [u8; 32] {
        [0; 32]
    }
}

impl Server {
    /// Creates a zone with the defaults of Cloudflare and these records.
    pub(super) fn zone(&self, name: &str, records: &[Value]) {
        let path = format!("{ZONES}/{name}");
        self.insert(&path, json!({ "id": name, "name": name }));
        for (setting, value) in [("ssl", "full"), ("min_tls_version", "1.0")] {
            self.insert(&format!("{path}/settings/{setting}"), json!({ "value": value }));
        }
        // An unknown field is one that the provider does not declare.
        let bots = json!({ "fight_mode": false, "using_latest_model": true });
        self.insert(&format!("{path}/bot_management"), bots);
        let managed = json!({ "id": "ddos", "kind": "managed", "phase": "ddos_l7" });
        self.insert(&format!("{path}/rulesets/ddos"), managed);
        for record in records {
            self.insert_record(name, record);
        }
    }

    pub(super) fn insert_record(&self, zone: &str, record: &Value) {
        let mut state = self.0.lock().unwrap();
        let answer =
            state.cloudflare("POST", &format!("{ZONES}/{zone}/dns_records"), record.clone());
        assert_eq!(answer.0, 200);
    }

    /// Creates an organization with these owners.
    pub(super) fn organization(&self, name: &str, owners: &[&str]) {
        self.insert(&format!("orgs/{name}"), json!({ "login": name, "company": "Example" }));
        for login in owners {
            let member = json!({ "login": login, "role": "admin", "is_invited": false });
            self.insert(&format!("orgs/{name}/memberships/{login}"), member);
        }
    }

    pub(super) fn insert(&self, path: &str, resource: Value) {
        self.0.lock().unwrap().resources.insert(path.to_owned(), resource);
    }

    /// Renames a repository of `alice`, whose old name then leads to the new one.
    pub(super) fn rename(&self, old: &str, new: &str) {
        let [old, new] = [old, new].map(|name| format!("repos/alice/{name}"));
        let mut state = self.0.lock().unwrap();
        let mut repository = state.resources.remove(&old).unwrap();
        repository["full_name"] = new.trim_start_matches("repos/").into();
        state.resources.insert(new.to_lowercase(), repository);
        state.moved.insert(old, new.to_lowercase());
    }

    pub(super) fn remove(&self, path: &str) {
        self.0.lock().unwrap().resources.remove(path).unwrap();
    }

    /// Lets a zone or region of Google Cloud not answer.
    pub(super) fn hide(&self, place: Option<&'static str>) {
        self.0.lock().unwrap().unreachable = place;
    }

    /// Lets paths with this end get no answer.
    pub(super) fn silence(&self, end: &'static str) {
        self.0.lock().unwrap().silent = Some(end);
    }

    /// Returns the DNS records of the zone `example.org`.
    pub(super) fn records(&self) -> Vec<Value> {
        self.0.lock().unwrap().below(&format!("{ZONES}/example.org/dns_records"))
    }

    /// Returns the resource whose path ends with `end`.
    pub(super) fn get(&self, end: &str) -> Value {
        let state = self.0.lock().unwrap();
        state
            .resources
            .iter()
            .find(|(path, _)| path.ends_with(end))
            .map_or(Value::Null, |it| it.1.clone())
    }

    pub(super) fn state(&self) -> BTreeMap<String, Value> {
        self.0.lock().unwrap().resources.clone()
    }

    /// Limits the rate for this time.
    pub(super) fn limit(&self, time: Duration) {
        self.0.lock().unwrap().limited = Some(Instant::now() + time);
    }

    /// Lets requests fail, or completes what has been requested.
    pub(super) fn fail(&self, faults: Option<StdRng>) {
        let mut state = self.0.lock().unwrap();
        (state.is_busy, state.faults) = (false, faults);
    }

    /// Returns the paths of the requests since the last call.
    pub(super) fn asked(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap().asked)
    }

    /// Deletes a machine without its disk, as a user does.
    pub(super) fn delete_machine(&self, name: &str) {
        let end = format!("/instances/{name}");
        let mut state = self.0.lock().unwrap();
        state.resources.retain(|path, _| !path.ends_with(&end));
        state.use_address(name, "RESERVED");
    }

    /// Returns the paths of what holds data.
    pub(super) fn data(&self) -> BTreeSet<String> {
        let holds_data = |path: &String| {
            let kind = path.rsplit('/').nth(1).unwrap_or_default();
            path.starts_with("repos/")
                || ["zones", "b", "disks", "instances", "addresses"].contains(&kind)
        };
        self.state().into_keys().filter(holds_data).collect()
    }

    /// Changes some fields, and adds and removes some resources.
    pub(super) fn change_by_hand(&self, vendor: &str, random: &mut StdRng) {
        let mut state = self.0.lock().unwrap();
        let removable = |path: &String| {
            let kind = path.rsplit('/').nth(1).unwrap_or_default();
            ["dns_records", "firewalls", "memberships"].contains(&kind)
        };
        let paths: Vec<_> = state.resources.keys().cloned().collect();
        for path in paths {
            if removable(&path) && !path.ends_with("/alice") && random.random_ratio(1, 4) {
                state.resources.remove(&path);
                continue;
            }
            let resource = state.resources.get_mut(&path).unwrap();
            for (field, value) in resource.as_object_mut().into_iter().flatten() {
                let is_known = ["has_wiki", "private", "fight_mode", "autoDelete"];
                if is_known.contains(&&**field) || field == "archived" {
                    *value = random.random::<bool>().into();
                } else if ["blog", "description"].contains(&&**field) || path.ends_with("/ssl") {
                    *value = "off".into();
                }
            }
        }
        let Some(name) = ["x", "y"].choose(random) else { return };
        match vendor {
            "cloudflare" => {
                let record = json!({ "name": format!("{name}.example.org"), "type": "A",
                    "content": "203.0.113.9", "ttl": 60, "proxied": true });
                state.cloudflare("POST", &format!("{ZONES}/example.org/dns_records"), record);
            }
            "github" => {
                let repository = json!({ "name": name, "private": false });
                state.github("POST", "orgs/lab/repos", "", repository);
                let member = format!("orgs/lab/memberships/{name}");
                state.github("PUT", &member, "", json!({ "role": "member" }));
            }
            _ => {
                let rule = json!({ "name": name, "allowed": [] });
                state.create(&format!("{PROJECT}/global/firewalls"), rule);
                let disk = json!({ "name": name, "sizeGb": "10" });
                state.create(&format!("{PROJECT}/zones/europe-west1-b/disks"), disk);
            }
        }
    }
}

/// Returns an answer of Google, which leaves out a list without items.
fn list(kind: &str, items: &[Value]) -> Value {
    if items.is_empty() { json!({ "kind": kind }) } else { json!({ "kind": kind, "items": items }) }
}

fn text<'a>(resource: &'a Value, field: &str) -> &'a str {
    resource[field].as_str().unwrap_or_default()
}

impl State {
    /// Returns the resources directly below a path.
    fn below(&self, path: &str) -> Vec<Value> {
        let all = self.resources.iter();
        let all = all.filter(|(it, _)| it.rsplit_once('/').is_some_and(|it| it.0 == path));
        all.map(|(_, it)| it.clone()).collect()
    }

    /// Changes the fields of a resource.
    fn patch(&mut self, path: &str, fields: Value) -> Option<Value> {
        let resource = self.resources.get_mut(path)?;
        let Value::Object(fields) = fields else { return None };
        let resource = resource.as_object_mut()?;
        resource.extend(fields);
        // GitHub has no text in place of an empty one.
        resource.retain(|_, value| value != "");
        Some(resource.clone().into())
    }

    /// Returns whether a zone can't have a record beside the others:
    /// <https://developers.cloudflare.com/api/resources/dns/subresources/records/methods/create/>
    fn refuses(&self, path: &str, zone: &str, record: &Value) -> bool {
        let is_exclusive =
            |it: &Value| it["type"] == "CNAME" || it["type"] == "NS" && it["name"] != *zone;
        let others = self.below(path).into_iter().filter(|it| it["id"] != record["id"]);
        let mut same = others.filter(|it| it["name"] == record["name"]);
        let is_same = |it: &Value| {
            ["type", "content", "priority"].iter().all(|field| it[field] == record[field])
        };
        let is_known =
            ["A", "CAA", "CNAME", "MX", "NS", "SRV", "TXT"].contains(&text(record, "type"));
        !is_known || same.any(|it| is_exclusive(record) || is_exclusive(&it) || is_same(&it))
    }

    /// Makes the changes of a batch, or none if one is refused.
    fn batch(&mut self, path: &str, zone: &str, batch: &Value) -> Option<Value> {
        let before = self.resources.clone();
        let all = |kind: &str| batch[kind].as_array().cloned().unwrap();
        let mut is_done = [all("deletes"), all("patches"), all("posts")].concat().len() <= 200;
        for it in all("deletes") {
            is_done &= self.resources.remove(&format!("{path}/{}", text(&it, "id"))).is_some();
        }
        for it in all("patches") {
            let record = self.patch(&format!("{path}/{}", text(&it, "id")), it);
            is_done &= record.is_some_and(|it| !self.refuses(path, zone, &it));
        }
        for it in all("posts") {
            is_done &= self.cloudflare("POST", path, it).0 == 200;
        }
        if !is_done {
            self.resources = before;
        }
        is_done.then(|| batch.clone())
    }

    /// <https://developers.cloudflare.com/api/>
    fn cloudflare(&mut self, method: &str, path: &str, mut body: Value) -> Answer {
        let segments: Vec<_> = path.split('/').skip(3).collect();
        let result = match (method, &segments[..]) {
            ("GET", [] | [_, "dns_records"]) => Some(self.below(path).into()),
            // The list does not contain the rules.
            ("GET", [_, "rulesets"]) => {
                let mut all = self.below(path);
                for ruleset in &mut all {
                    ruleset.as_object_mut().unwrap().remove("rules");
                }
                Some(all.into())
            }
            ("GET", _) => self.resources.get(path).cloned(),
            ("PATCH", [_, "settings", _]) | ("PUT", [_, "bot_management"]) => {
                self.patch(path, body)
            }
            ("PUT", [zone, "rulesets", "phases", phase, "entrypoint"]) => {
                body["id"] = (*phase).into();
                body["phase"] = (*phase).into();
                body["kind"] = "zone".into();
                if body["description"].is_null() {
                    body["description"] = "".into();
                }
                for rule in body["rules"].as_array_mut().unwrap() {
                    rule["version"] = "1".into();
                    if rule["enabled"].is_null() {
                        rule["enabled"] = true.into();
                    }
                }
                let path = format!("{ZONES}/{zone}/rulesets/{phase}");
                self.resources.insert(path, body.clone());
                Some(body)
            }
            ("POST", [zone, "dns_records", "batch"]) => {
                let path = path.trim_end_matches("/batch");
                match self.batch(path, zone, &body) {
                    None => {
                        return (400, json!({ "success": false, "errors": [{ "code": 81053 }] }));
                    }
                    done => done,
                }
            }
            ("POST", [zone, "dns_records"]) => {
                if let Some(data) = body["data"].as_object() {
                    let parts = data.values().map(Value::to_string).collect::<Vec<_>>();
                    body["content"] = parts.join(" ").into();
                }
                if self.refuses(path, zone, &body) {
                    return (400, json!({ "success": false, "errors": [{ "code": 81053 }] }));
                }
                body["id"] = blake3::hash(body.to_string().as_bytes()).to_hex()[..32].into();
                if body["meta"].is_null() {
                    body["meta"] = json!({});
                }
                let path = format!("{path}/{}", body["id"].as_str().unwrap());
                self.resources.insert(path, body.clone());
                Some(body)
            }
            ("DELETE", [_, "rulesets", _]) => self.resources.remove(path),
            _ => panic!("{method} {path}"),
        };
        let status = if result.is_some() { 200 } else { 404 };
        (status, json!({ "success": result.is_some(), "errors": [], "result": result }))
    }

    /// <https://docs.github.com/en/rest>
    fn github(&mut self, method: &str, path: &str, query: &str, mut body: Value) -> Answer {
        // Names have no case.
        let path = &*path.to_lowercase();
        if method == "GET"
            && let Some(new) = self.moved.get(path)
        {
            let url = format!("https://api.github.com/repositories/{new}");
            return (301, json!({ "message": "Moved Permanently", "url": url }));
        }
        let segments: Vec<_> = path.split('/').collect();
        let answer = match (method, &segments[..]) {
            ("GET", ["user"]) => Some(json!({ "login": "alice" })),
            ("GET", ["orgs", organization, list @ ("members" | "invitations")]) => {
                let mut all = self.below(&format!("orgs/{organization}/memberships"));
                all.retain(|it| it["is_invited"] == (*list == "invitations"));
                if *list == "members" {
                    all.retain(|it| {
                        query.contains(&format!("role={}&", it["role"].as_str().unwrap()))
                    });
                    for member in &mut all {
                        *member = json!({ "login": member["login"] });
                    }
                } else {
                    all.iter_mut().filter(|it| it["role"] == "member").for_each(|it| {
                        it["role"] = "direct_member".into();
                    });
                }
                Some(all.into())
            }
            ("GET", ["orgs" | "user", .., "repos"]) => {
                let owner = if segments[0] == "orgs" { segments[1] } else { "alice" };
                let mut all = self.below(&format!("repos/{owner}"));
                for repository in &mut all {
                    repository.as_object_mut().unwrap().remove("allow_squash_merge");
                }
                Some(all.into())
            }
            ("GET", _) => self.resources.get(path.trim_start_matches("repositories/")).cloned(),
            ("POST", ["orgs", _, "repos"] | ["user", "repos"]) => {
                let owner = if segments[0] == "orgs" { segments[1] } else { "alice" };
                let name = format!("{owner}/{}", body["name"].as_str().unwrap());
                let path = format!("repos/{}", name.to_lowercase());
                if self.resources.contains_key(&path) {
                    return (422, json!({ "message": "Repository creation failed." }));
                }
                // A new repository is not archived, whatever the request says.
                let defaults = json!({ "full_name": name, "archived": false, "has_wiki": true,
                    "has_issues": true, "has_projects": true });
                body.as_object_mut().unwrap().extend(defaults.as_object().unwrap().clone());
                self.resources.insert(path, body.clone());
                return (201, body);
            }
            ("PATCH", ["repos", ..]) => {
                let is_archived = self.resources.get(path).is_some_and(|it| it["archived"] == true);
                if is_archived && body["archived"] != false {
                    let message = "Repository was archived so is read-only.";
                    return (403, json!({ "message": message }));
                }
                self.patch(path, body)
            }
            ("PATCH", ["orgs", _]) => self.patch(path, body),
            // One who is not a member is invited.
            ("PUT", ["orgs", _, "memberships", login]) => {
                body["login"] = (*login).into();
                let is_member =
                    self.resources.get(path).is_some_and(|it| it["is_invited"] == false);
                body["is_invited"] = (!is_member).into();
                self.resources.insert(path.to_owned(), body.clone());
                Some(body)
            }
            ("DELETE", _) => match self.resources.remove(path) {
                Some(_) => return (204, Value::Null),
                None => None,
            },
            _ => panic!("{method} {path}"),
        };
        answer.map_or((404, json!({ "message": "Not Found" })), |it| (200, it))
    }

    /// <https://docs.cloud.google.com/storage/docs/json_api/v1> and
    /// <https://docs.cloud.google.com/iam/docs/reference/rest/v1/projects.serviceAccounts>
    fn storage(&mut self, method: &str, path: &str, mut body: Value) -> Answer {
        let bucket = path.strip_suffix("/iam");
        let answer = match (method, bucket) {
            ("GET", Some(bucket)) if self.resources.contains_key(bucket) => {
                let policy = self.resources.get(path).cloned();
                Some(policy.unwrap_or_else(|| json!({ "etag": "CAE=", "bindings": [] })))
            }
            ("GET", _) if path.ends_with("/b") || path.ends_with("/o") => {
                Some(list("storage#buckets", &self.below(path)))
            }
            ("GET", _) => self.resources.get(path).cloned(),
            ("PUT", Some(_)) => {
                assert_eq!(body["etag"], "CAE=");
                self.resources.insert(path.to_owned(), body.clone());
                Some(body)
            }
            ("PATCH", _) => self.patch(path, body),
            ("POST", _) => {
                let name = if path.ends_with("/serviceAccounts") {
                    "locket@example.iam.gserviceaccount.com".to_owned()
                } else {
                    body["name"].as_str().unwrap().to_owned()
                };
                let path = format!("{path}/{name}");
                if self.resources.contains_key(&path) {
                    return (409, json!({ "error": { "code": 409 } }));
                }
                body["selfLink"] = format!("https://www.googleapis.com/{path}").into();
                self.resources.insert(path, body.clone());
                Some(body)
            }
            // A bucket that is not empty is not deleted.
            ("DELETE", _) if self.below(&format!("{path}/o")).is_empty() => {
                self.resources.remove(&format!("{path}/iam"));
                self.resources.remove(path);
                return (204, Value::Null);
            }
            _ => return (409, json!({ "error": { "code": 409 } })),
        };
        answer.map_or((404, json!({ "error": { "code": 404 } })), |it| (200, it))
    }

    fn create(&mut self, path: &str, mut resource: Value) -> bool {
        let path = format!("{path}/{}", resource["name"].as_str().unwrap());
        resource["selfLink"] = format!("https://www.googleapis.com/{path}").into();
        let is_new = !self.resources.contains_key(&path);
        if is_new {
            self.resources.insert(path, resource);
        }
        is_new
    }

    /// <https://docs.cloud.google.com/compute/docs/reference/rest/v1>
    fn compute(&mut self, method: &str, path: &str, query: &str, body: Value) -> Answer {
        let segments: Vec<_> = path.split('/').skip(4).collect();
        let operation = |status| {
            json!({ "kind": "compute#operation", "status": status,
                "selfLink": format!("https://www.googleapis.com/{PROJECT}/global/operations/1") })
        };
        if segments.last() == Some(&"wait") {
            // It can return before the operation is done.
            let status = if std::mem::take(&mut self.is_busy) { "RUNNING" } else { "DONE" };
            return (200, operation(status));
        }
        if method == "GET" {
            let answer = match segments[..] {
                ["aggregated", kind] => Some(self.aggregated(kind, query)),
                [.., "firewalls"] => Some(list("compute#firewallList", &self.below(path))),
                _ => self.resources.get(path).cloned(),
            };
            return answer.map_or((404, json!({ "error": { "code": 404 } })), |it| (200, it));
        }
        let refused = |reason: &str| (400, json!({ "error": { "code": 400, "message": reason } }));
        if std::mem::take(&mut self.is_busy) {
            return refused("resourceNotReady");
        }
        // An error can quote the request.
        if body["machineType"].as_str().is_some_and(|ty| ty.ends_with("/none")) {
            return refused(&body.to_string());
        }
        let is_done = match (method, &segments[..]) {
            ("PATCH", _) => self.patch(path, body).is_some(),
            ("DELETE", _) => self.delete(path),
            ("POST", [.., "instances"]) => self.create_machine(path, body),
            ("POST", [.., "addresses"]) => {
                let mut address = body;
                let number = address["name"].as_str().unwrap().len() + 1;
                address["address"] = format!("203.0.113.{number}").into();
                address["status"] = "RESERVED".into();
                self.create(path, address)
            }
            ("POST", [.., "firewalls" | "resourcePolicies"]) => self.create(path, body),
            ("POST", [.., action]) => {
                let path = path.rsplit_once('/').unwrap().0;
                let now = self.resources.get(path).cloned().unwrap_or_default();
                let size = |of: &Value| of["sizeGb"].as_str().and_then(|it| it.parse::<u64>().ok());
                let changed = match *action {
                    "resize" if size(&body) > size(&now) => body,
                    // A disk has at most one policy.
                    "addResourcePolicies" if now["resourcePolicies"][0].is_null() => body,
                    "removeResourcePolicies" => json!({ "resourcePolicies": [] }),
                    "setTags" => json!({ "tags": body }),
                    "setDiskAutoDelete" => {
                        let mut disks = now["disks"].clone();
                        let mut all = disks.as_array_mut().unwrap().iter_mut();
                        let device = query.rsplit('=').next().unwrap();
                        let disk = all.find(|disk| disk["deviceName"] == device).unwrap();
                        disk["autoDelete"] = false.into();
                        json!({ "disks": disks })
                    }
                    _ => return refused("invalid"),
                };
                self.patch(path, changed).is_some()
            }
            _ => false,
        };
        if !is_done {
            return refused("invalid");
        }
        self.is_busy = true;
        (200, operation("RUNNING"))
    }

    /// Returns the resources of a kind by zones and regions, with the `fields` of the query.
    fn aggregated(&self, kind: &str, query: &str) -> Value {
        let mut places =
            json!({ "zones/asia-east1-a": { "warning": { "code": "NO_RESULTS_ON_PAGE" } } });
        for (path, resource) in &self.resources {
            let Some(rest) = path.strip_prefix(PROJECT) else { continue };
            let [_, area, place, of_kind, _] = rest.split('/').collect::<Vec<_>>()[..] else {
                continue;
            };
            if of_kind == kind && self.unreachable == Some(place) {
                places[format!("{area}/{place}")]["warning"] = json!({ "code": "UNREACHABLE" });
            } else if of_kind == kind {
                let mut resource = resource.clone();
                let mut fields = query.split(|it: char| !it.is_alphabetic());
                resource
                    .as_object_mut()
                    .unwrap()
                    .retain(|name, _| fields.clone().any(|it| it == name));
                assert!(fields.any(|it| it == "nextPageToken"));
                let all = &mut places[format!("{area}/{place}")][kind];
                if all.is_null() {
                    *all = json!([]);
                }
                all.as_array_mut().unwrap().push(resource);
            }
        }
        if !query.contains("items/*/warning/code") {
            let places = places.as_object_mut().into_iter().flatten();
            places.for_each(|(_, it)| drop(it.as_object_mut().unwrap().remove("warning")));
        }
        json!({ "kind": "compute#aggregatedList", "items": places })
    }

    /// A disk with the name of the new machine is attached to it:
    /// <https://docs.cloud.google.com/compute/docs/reference/rest/v1/instances/insert>
    fn create_machine(&mut self, path: &str, mut machine: Value) -> bool {
        let name = machine["name"].as_str().unwrap().to_owned();
        let (zone, new) =
            (path.rsplit_once('/').unwrap().0, &machine["disks"][0]["initializeParams"]);
        let disk = json!({ "name": name, "sizeGb": new["diskSizeGb"],
            "resourcePolicies": new["resourcePolicies"] });
        if self.resources.contains_key(&format!("{path}/{name}")) {
            return false;
        }
        self.create(&format!("{zone}/disks"), disk);
        machine["disks"] = json!([{ "source": format!("https://www.googleapis.com/{zone}/disks/{name}"),
            "deviceName": "persistent-disk-0", "autoDelete": false }]);
        machine["machineType"] = format!(
            "https://www.googleapis.com/{PROJECT}/{}",
            machine["machineType"].as_str().unwrap()
        )
        .into();
        machine["tags"]["fingerprint"] = "42".into();
        self.use_address(&name, "IN_USE");
        self.create(path, machine)
    }

    fn use_address(&mut self, name: &str, status: &str) {
        let end = format!("/addresses/{name}");
        let address = self.resources.iter_mut().find(|(path, _)| path.ends_with(&end));
        address.unwrap().1["status"] = status.into();
    }

    /// Deletes a resource that no other uses.
    fn delete(&mut self, path: &str) -> bool {
        let Some(resource) = self.resources.get(path).cloned() else { return false };
        let is_used = self.resources.values().any(|it| {
            let uses = [&it["disks"][0]["source"], &it["resourcePolicies"][0]];
            uses.iter().any(|it| {
                it.as_str().is_some_and(|it| it.ends_with(path.trim_start_matches("compute/v1/")))
            })
        });
        if is_used || resource["status"] == "IN_USE" {
            return false;
        }
        if let Some(disk) = resource["disks"][0]["source"].as_str() {
            if resource["disks"][0]["autoDelete"] == true {
                self.resources.remove(disk.trim_start_matches("https://www.googleapis.com/"));
            }
            self.use_address(path.rsplit('/').next().unwrap(), "RESERVED");
        }
        self.resources.remove(path);
        true
    }
}
