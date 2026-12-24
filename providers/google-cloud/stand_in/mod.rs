//! A Google Cloud project, served over the APIs of Compute Engine, IAM and Cloud Storage.

mod storage;

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use bytes::Bytes;
use http::{Method, StatusCode, header};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::image::{DISK, staged};
use crate::providers::{Failures, Provider, Refusal, answer, bearer, body, empty, numbered, with};

/// The id of the StandIn Cloud project.
pub const PROJECT: &str = "acme";

/// The number of the project.
pub const NUMBER: u64 = 123_456_789;

/// The endpoint at which StandIn exchanges a service account's assertion for an access token.
const TOKEN_URI: &str = "https://oauth2.googleapis.com/token";

pub(crate) const ADDRESS: &str = "203.0.113.7";

/// The private key of the stand-in's service account, generated only for the simulation.
pub(crate) const SERVICE_ACCOUNT_KEY: &str = "-----BEGIN PRIVATE KEY-----
MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQDZWtayhqClF476
aAQcWPIO39lTG3xov4fwStgAeRUdHVP/YmIaT/TQakxV/N6DU54IUaChSucUnTsk
KYrH57NmXjCgGOcQ9f3jnNu53V/cKzphQINaf4rYTH828235AgKBbgLYSVEQbgs4
GWz5dsibNxzT9fV2kMQfhnLAtY3s1Y84cCuEWs39mkZPe4bcrIawudvL/KMH9Dpd
5Q+Uy/YL5Ln+9oIOeNiC0yLccXn/a6Z+rv5OXvZmHcJqVH+bLqwaE4nYOl1Pe93d
vD64/6cWmjlBDKzSgPW2i2k974ya9EJDNcfyCDeQrX2dl9s93okGEHnUw4FlQ5vf
3d13UPI/AgMBAAECggEAYcp6+kuUD3MwAv21i8OA9KxGLRwat04lLTmfQWc41qaR
Wj+7f7cloHeS7MUen9uJKJkBOlBm82FicHy4UgSvNImAOye5Hmpu1m+GdHNjY72X
QJY0Aw2LPJH+Uoznl7cNxYnngcRK0qeQKKdX3k1RKHR9ZegtjjDH7J8jFg0ZU8pV
f0sbA9Wli0Fjj/dQv0+WfYjUd8lGQijPNqgdeN6235IwFyFA3dPJAJgJa8ohf51Q
vpNh3glyAhjh/Wv9xPfBLqA7XLCKtZ0W+6/H00RZW22x973oOnxYPzXAZg8dC+Yf
HFKDZQ+K1qBngGcbg/2N5F3XPHeFMzorq/QFBrfwYQKBgQD1TMPHXzojpx4t/2jJ
35wUYH9sH1MxqTaMFepJF/dfhof8hsvmoK8YLIFgOFU7YOWQOQ7N5ABilko+x/xH
M1rhZF8UcdfJKaZY2gEtb0/t3UwJjABaRYq2TQFevxf9I97eNoqRfeWZ/5u32dxh
kd35YAqARdra6flsRzqBU/8mdwKBgQDi1gPaEwdEWad/kNV9FTt1leHB43K16VCs
iDK4ugUoZRclv0dGgjhWJuf6RwHtPE4RKvh7apnknH1wcbC7iA8xgJxAx0ucck7A
RZGs8tRN7rwJkCILmOLYdsVO7ehTGThWDNQOQmD0KQwX4949M0b03W9KwBy+6BB+
jNDYdYNceQKBgBloLg8Eaf0vXgzdm3jtVDk4FXqZdAB8yk2QJ4gSl2ipgoRBYfUt
R3V1hqD0tL9FtgFOJ55jszaC4oXGKPcm9o7J2p8/e142lig1zFFsahb1CN8kRRUU
ht2C9FVf7ZgmkvrpI0kWhSWCOBq+0fi5JwihTfUjRxvNiCwS5JhontDZAoGBAJhv
K617xhFnkkkGgoEJKKjvLQQHngmjHcSjzjoXP+oSbQi/zt0SG1vBz3iACUpskSW2
U79UNtDLXPyYWiTb3SHuBJL/ms8qfcN1vNyVXph0i0Z95nMWrbK7tgJBnDNjqlkh
S8u9TbwmbWsMhUdpUxCwUd7Q1UBxYMw6QwqDheA5AoGBAOfMbnrmWOEku6t6qher
RZQDwC4FjCqEbrwA0/KqevAwxTRcIjWbMPvjK+H7S8FsD+i66V/9oelEyiIiXBsv
azpueuQeP1OuG2kUfkNrjnypq+e8XkIlTnFTUB1fbj7SqtRIlbP1KxiDo8kTgmGv
0GOR2Mq++5DnA1+/pGXMsEAf
-----END PRIVATE KEY-----
";

/// A service account of StandIn Cloud, in the format in which StandIn writes its key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceAccount {
    pub r#type: String,
    pub client_email: String,
    pub private_key: String,
    pub token_uri: String,
}

impl Default for ServiceAccount {
    fn default() -> ServiceAccount {
        ServiceAccount {
            r#type: "service_account".to_owned(),
            client_email: format!("locket@{PROJECT}.iam.gserviceaccount.com"),
            private_key: SERVICE_ACCOUNT_KEY.to_owned(),
            token_uri: TOKEN_URI.to_owned(),
        }
    }
}

/// A StandIn Cloud project.
#[derive(Debug)]
pub struct StandIn {
    pub project: String,
    pub number: u64,
    pub account: ServiceAccount,
    pub compute: BTreeMap<String, BTreeMap<String, Value>>,
    pub requests: Vec<(Method, String)>,
    pub buckets: BTreeMap<String, Value>,
    /// The names of buckets that another project has.
    pub taken: BTreeSet<String>,
    /// The policy of each managed folder of a bucket, by the bucket's name and the folder's.
    pub folders: BTreeMap<(String, String), Value>,
    pub objects: BTreeMap<(String, String), Vec<u8>>,
    /// Each upload in progress, as its bucket, its name and the bytes received so far.
    pub uploads: BTreeMap<String, (String, String, Vec<u8>)>,
    pub(crate) parts: BTreeMap<String, BTreeMap<u32, Vec<u8>>>,
    pub pools: BTreeMap<String, Value>,
    /// Each provider of a pool, by the pool's id and the provider's id.
    pub providers: BTreeMap<(String, String), Value>,
    pub(crate) tokens: BTreeMap<String, String>,
    /// Each Compute Engine operation, by its name: its link, and the polls for which it is still
    /// `RUNNING`.
    pub(crate) operations: BTreeMap<String, (String, u32)>,
    pub(crate) failures: Failures,
}

impl Default for StandIn {
    fn default() -> StandIn {
        StandIn {
            project: PROJECT.to_owned(),
            number: NUMBER,
            account: ServiceAccount::default(),
            compute: BTreeMap::new(),
            requests: Vec::new(),
            buckets: BTreeMap::new(),
            taken: BTreeSet::new(),
            folders: BTreeMap::new(),
            objects: BTreeMap::new(),
            uploads: BTreeMap::new(),
            parts: BTreeMap::new(),
            pools: BTreeMap::new(),
            providers: BTreeMap::new(),
            tokens: BTreeMap::new(),
            operations: BTreeMap::new(),
            failures: Failures::default(),
        }
    }
}

impl Provider for StandIn {
    fn names(&self) -> &'static [&'static str] {
        &["*.googleapis.com"]
    }

    fn token(&self) -> String {
        json!(self.account).to_string()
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
        let compute = self.compute.iter().flat_map(|(collection, resources)| {
            resources
                .keys()
                .map(move |name| format!("{collection} {name}"))
        });
        let buckets = self.buckets.keys().map(|name| format!("bucket {name}"));
        let staging = |bucket: &String| {
            let labels = self.buckets.get(bucket).map(|bucket| &bucket["labels"]);
            labels.is_none_or(|labels| labels.get("locket-host").is_some())
        };
        let objects = self.objects.keys();
        let objects = objects.filter(|(bucket, _)| staging(bucket));
        let objects = objects.map(|(bucket, name)| format!("object {bucket}/{name}"));
        let uploads = self.uploads.values();
        let uploads = uploads.map(|(bucket, name, _)| format!("upload {bucket}/{name}"));
        let pools = self.pools.keys().map(|id| format!("pool {id}"));
        let providers = self.providers.keys();
        let providers = providers.map(|(pool, id)| format!("provider {pool}/{id}"));
        let resources = compute.chain(buckets).chain(objects).chain(uploads);
        let mut resources: Vec<String> = resources.chain(pools).chain(providers).collect();
        resources.sort();
        resources
    }

    fn answer(&mut self, request: &http::Request<Bytes>, now: Duration) -> http::Response<Bytes> {
        let (host, path) = (
            request.uri().host().unwrap_or_default(),
            request.uri().path(),
        );
        if let Some(refusal) = self.failures.refusal(now) {
            return storage::declined(request, refusal);
        }
        let method = request.method().clone();
        let compute = format!("/compute/v1/projects/{}/", self.project);
        let session = method == Method::PUT
            && path.starts_with("/upload/")
            && request
                .uri()
                .query()
                .is_some_and(|query| query.contains("upload_id="));
        let json_api = host == "storage.googleapis.com"
            && (path.starts_with("/storage/") || path.starts_with("/upload/"))
            && !session;
        let federated = [
            "oauth2.googleapis.com",
            "sts.googleapis.com",
            "storage.googleapis.com",
        ];
        let authorized = bearer(request)
            .and_then(|token| self.tokens.get(token))
            .is_some_and(|principal| *principal == self.principal());
        if (json_api || !federated.contains(&host)) && !authorized {
            return storage::unauthenticated();
        }
        match host {
            "oauth2.googleapis.com" if method == Method::POST && path == "/token" => {
                self.assertion(request, now)
            }
            "oauth2.googleapis.com" => absent(path),
            "compute.googleapis.com" => {
                let path = path
                    .strip_prefix(compute.as_str())
                    .unwrap_or(path)
                    .to_owned();
                self.compute(request, &path)
            }
            "cloudresourcemanager.googleapis.com"
                if path == format!("/v3/projects/{}", self.project) =>
            {
                let name = format!("projects/{}", self.number);
                answer(
                    StatusCode::OK,
                    &json!({ "name": name, "projectId": self.project }),
                )
            }
            "cloudresourcemanager.googleapis.com" => absent(path),
            "iam.googleapis.com" => self.iam(request),
            "sts.googleapis.com" => self.exchange(request, now),
            _ => self.storage(request),
        }
    }

    /// Returns the public address of the instance `instance`, or `None` if it has none.
    fn address(&self, instance: &str) -> Option<IpAddr> {
        let instance = self.resource("instances", instance)?;
        let address = &instance["networkInterfaces"][0]["accessConfigs"][0]["natIP"];
        address.as_str()?.parse().ok()
    }

    /// Returns whether a TCP connection from the internet reaches `address`: if it is an
    /// instance's, a firewall rule of the instance's network admits the port.
    fn reaches(&self, address: SocketAddr) -> bool {
        let of = |instance: &&Value| {
            let listed = &instance["networkInterfaces"][0]["accessConfigs"][0]["natIP"];
            listed.as_str().and_then(|listed| listed.parse().ok()) == Some(address.ip())
        };
        let Some(instance) = self.resources("instances").find(of) else {
            return true;
        };
        let network = used(instance, "/networkInterfaces/0/network");
        let rules = self.resources("firewalls");
        let mut rules = rules.filter(|rule| used(rule, "/network") == network);
        let port = json!(address.port().to_string());
        rules.any(|rule| {
            let mut allowed = rule["allowed"].as_array().into_iter().flatten();
            allowed.any(|it| {
                let mut ports = it["ports"].as_array().into_iter().flatten();
                it["IPProtocol"] == "tcp" && ports.any(|admitted| *admitted == port)
            })
        })
    }

    fn machines(&self) -> BTreeMap<String, bool> {
        let instances = self.compute.get("instances").into_iter().flatten();
        let runs = |instance: &Value| instance["status"] == "RUNNING";
        let machines = instances.map(|(name, instance)| (name.clone(), runs(instance)));
        machines.collect()
    }

    /// Returns the disk in the archive from which the image of the machine's boot disk was imported.
    fn disk(&self, name: &str) -> Option<Vec<u8>> {
        let disks = self.resource("instances", name)?["disks"].as_array()?;
        let boot = disks.iter().find(|disk| disk["boot"] == json!(true))?;
        let image = last(boot["initializeParams"]["sourceImage"].as_str()?);
        let source = self.resource("images", image)?["rawDisk"]["source"].as_str()?;
        let source = source.strip_prefix("https://storage.googleapis.com/")?;
        let (bucket, object) = source.split_once('/')?;
        let archive = self.objects.get(&(bucket.to_owned(), object.to_owned()))?;
        Some(staged(archive, DISK))
    }
}

/// The fields by which a resource of one collection uses a resource of another: the collection, the
/// JSON pointer of the link, and the collection linked to.
const USES: [(&str, &str, &str); 2] = [
    ("instances", "/networkInterfaces/0/network", "networks"),
    ("firewalls", "/network", "networks"),
];

fn used<'a>(resource: &'a Value, pointer: &str) -> Option<&'a str> {
    resource.pointer(pointer)?.as_str().map(last)
}

/// Applies the JSON merge patch `patch` to `value` (RFC 7396), as a `PATCH` to Compute Engine's API
/// does.
fn merge(value: &mut Value, patch: Value) {
    match (value, patch) {
        (Value::Object(value), Value::Object(patch)) => {
            for (key, patch) in patch {
                match patch {
                    Value::Null => {
                        value.remove(&key);
                    }
                    patch => merge(value.entry(key).or_insert(Value::Null), patch),
                }
            }
        }
        (value, patch) => *value = patch,
    }
}

/// Performs `action` on `resource`, of the collection `collection` in the project at `link`, with
/// the request's `body`, or returns Compute Engine's reason for refusing it.
fn act(
    resource: &mut Value,
    collection: &str,
    action: &str,
    body: &Value,
    link: &str,
) -> Option<Result<(), String>> {
    let gib = |size: &Value| size.as_str().and_then(|size| size.parse::<u64>().ok());
    match (collection, action) {
        ("instances", "stop") => resource["status"] = json!("TERMINATED"),
        ("instances", "start") => resource["status"] = json!("RUNNING"),
        ("instances", "setMachineType") => {
            if resource["status"] != "TERMINATED" {
                let refused = "The instance must be stopped before its machine type is changed.";
                return Some(Err(refused.to_owned()));
            }
            let machine_type = body["machineType"].as_str().unwrap_or_default();
            resource["machineType"] = json!(format!("{link}/{machine_type}"));
        }
        ("disks", "resize") => {
            let (has, asked) = (gib(&resource["sizeGb"]), gib(&body["sizeGb"]));
            if asked < has {
                let refused = "A disk cannot be made smaller.";
                return Some(Err(refused.to_owned()));
            }
            resource["sizeGb"] = body["sizeGb"].clone();
        }
        ("disks", "addResourcePolicies" | "removeResourcePolicies") => {
            let policies = |of: &Value| {
                of["resourcePolicies"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            };
            let named = policies(body);
            let mut kept = policies(resource);
            kept.retain(|policy| !named.contains(policy));
            if action == "addResourcePolicies" {
                kept.extend(named);
            }
            resource["resourcePolicies"] = json!(kept);
        }
        _ => return None,
    }
    Some(Ok(()))
}

fn operation(link: &str, running: bool) -> http::Response<Bytes> {
    let status = if running { "RUNNING" } else { "DONE" };
    let operation = json!({ "kind": "compute#operation", "name": last(link), "status": status, "selfLink": link });
    answer(StatusCode::OK, &operation)
}

fn paged<T>(
    failures: &Failures,
    request: &http::Request<Bytes>,
    items: Vec<T>,
) -> (Vec<T>, Option<String>) {
    let from = numbered(request, "pageToken").unwrap_or(0);
    let (page, next) = failures.page(items, from);
    (page, next.map(|next| next.to_string()))
}

fn last(link: &str) -> &str {
    link.rsplit('/').next().unwrap_or(link)
}

pub(crate) fn invalid(message: &str) -> http::Response<Bytes> {
    answer(
        StatusCode::BAD_REQUEST,
        &json!({ "error": { "code": 400, "message": message } }),
    )
}

pub(crate) fn absent(what: &str) -> http::Response<Bytes> {
    answer(
        StatusCode::NOT_FOUND,
        &json!({ "error": { "code": 404, "message": format!("{what} was not found") } }),
    )
}

impl StandIn {
    fn link(&self) -> String {
        let project = &self.project;
        format!("https://www.googleapis.com/compute/v1/projects/{project}")
    }

    fn principal(&self) -> String {
        format!("serviceAccount:{}", self.account.client_email)
    }

    fn started(&mut self, scope: &str) -> http::Response<Bytes> {
        let name = format!("operation-{}", self.operations.len() + 1);
        let link = format!("{}/{scope}/operations/{name}", self.link());
        let polls = self.failures.polls();
        self.operations.insert(name, (link.clone(), polls));
        operation(&link, polls > 0)
    }

    fn poll(&mut self, name: &str) -> http::Response<Bytes> {
        let Some((link, polls)) = self.operations.get_mut(name) else {
            return absent(name);
        };
        let running = *polls > 0;
        if running {
            *polls -= 1;
        }
        operation(link, running)
    }

    /// Returns the resource `name` of the collection `collection`, if it exists.
    #[must_use]
    pub fn resource(&self, collection: &str, name: &str) -> Option<&Value> {
        self.compute.get(collection)?.get(name)
    }

    fn resources(&self, collection: &str) -> impl Iterator<Item = &Value> {
        self.compute
            .get(collection)
            .into_iter()
            .flat_map(BTreeMap::values)
    }

    fn compute(&mut self, request: &http::Request<Bytes>, path: &str) -> http::Response<Bytes> {
        let (method, body) = (request.method(), body(request));
        let segments: Vec<&str> = path.split('/').collect();
        match (method.clone(), segments.as_slice()) {
            (Method::GET, [.., "operations", name])
            | (Method::POST, [.., "operations", name, "wait"]) => return self.poll(name),
            _ => {}
        }
        self.requests.push((method.clone(), path.to_owned()));
        let link = self.link();
        let (scope, rest) = match segments.as_slice() {
            ["aggregated", collection] if method == Method::GET => {
                return self.aggregated(request, collection);
            }
            ["global", rest @ ..] => ("global".to_owned(), rest),
            [kind @ ("zones" | "regions"), name, rest @ ..] => (format!("{kind}/{name}"), rest),
            _ => return absent(path),
        };
        match (method.clone(), rest) {
            (Method::GET, [collection]) => {
                let items: Vec<&Value> = self.resources(collection).collect();
                let (items, next) = paged(&self.failures, request, items);
                answer(
                    StatusCode::OK,
                    &json!({ "items": items, "nextPageToken": next }),
                )
            }
            (Method::POST, [collection]) => self.insert(&scope, collection, body),
            (Method::GET, [collection, name]) => match self.resource(collection, name) {
                Some(resource) => answer(StatusCode::OK, resource),
                None => absent(name),
            },
            (Method::PATCH, [collection, name]) => {
                let resources = self.compute.get_mut(*collection);
                match resources.and_then(|resources| resources.get_mut(*name)) {
                    Some(resource) => {
                        merge(resource, body);
                        self.started(&scope)
                    }
                    None => absent(name),
                }
            }
            (Method::DELETE, [collection, name]) => self.delete(&scope, collection, name),
            (Method::POST, [collection, name, action]) => {
                let resources = self.compute.get_mut(*collection);
                let Some(resource) = resources.and_then(|resources| resources.get_mut(*name))
                else {
                    return absent(name);
                };
                match act(resource, collection, action, &body, &link) {
                    Some(Ok(())) => self.started(&scope),
                    Some(Err(refused)) => invalid(&refused),
                    None => absent(path),
                }
            }
            _ => absent(path),
        }
    }

    fn aggregated(
        &self,
        request: &http::Request<Bytes>,
        collection: &str,
    ) -> http::Response<Bytes> {
        let project = format!("{}/", self.link());
        let mut scopes: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
        let resources = self.resources(collection).collect();
        let (resources, next) = paged(&self.failures, request, resources);
        for resource in resources {
            let link = resource["zone"].as_str().or(resource["region"].as_str());
            let link = link.unwrap_or_default();
            scopes
                .entry(link.strip_prefix(&project).unwrap_or(link))
                .or_default()
                .push(resource);
        }
        let items: BTreeMap<String, Value> = (scopes.into_iter())
            .map(|(scope, resources)| (scope.to_owned(), json!({ collection: resources })))
            .collect();
        answer(
            StatusCode::OK,
            &json!({ "items": items, "nextPageToken": next }),
        )
    }

    /// Inserts `resource` into `collection` in `scope` (`global`, `zones/<zone>` or
    /// `regions/<region>`), linked to its scope and to itself.
    fn insert(
        &mut self,
        scope: &str,
        collection: &str,
        mut resource: Value,
    ) -> http::Response<Bytes> {
        let name = resource["name"].as_str().unwrap_or_default().to_owned();
        if self.resource(collection, &name).is_some() {
            return storage::conflict(&name);
        }
        let uses = USES.iter().filter(|(user, _, _)| *user == collection);
        for (_, pointer, collection) in uses {
            let name = used(&resource, pointer);
            if let Some(name) = name.filter(|name| self.resource(collection, name).is_none()) {
                return absent(&format!("{collection} {name}"));
            }
        }
        let link = format!("{}/{scope}", self.link());
        if let Some((kind, _)) = scope.split_once('/') {
            resource[kind.trim_end_matches('s')] = json!(link);
        }
        resource["selfLink"] = json!(format!("{link}/{collection}/{name}"));
        resource["status"] = json!(match collection {
            "addresses" => "RESERVED",
            "instances" => "RUNNING",
            _ => "READY",
        });
        match collection {
            "instances" => {
                if let Err(refused) = self.attach(scope, &mut resource) {
                    return refused;
                }
            }
            "addresses" => {
                let assigned: Vec<&Value> = self
                    .resources(collection)
                    .map(|it| &it["address"])
                    .collect();
                let mut free = (7..).map(|host| json!(format!("203.0.113.{host}")));
                let free = free.find(|address| !assigned.contains(&address));
                resource["address"] = free.expect("an address is free");
            }
            _ => {}
        }
        let resources = self.compute.entry(collection.to_owned()).or_default();
        resources.insert(name, resource);
        self.started(scope)
    }

    /// Completes the instance `instance` in `scope`, a zone, before it is inserted: its machine
    /// type as a link, its internal address, its public address, and a disk for each attached disk
    /// its `initializeParams` describe.
    fn attach(&mut self, scope: &str, instance: &mut Value) -> Result<(), http::Response<Bytes>> {
        let machine_type = instance["machineType"].as_str().unwrap_or_default();
        instance["machineType"] = json!(format!("{}/{machine_type}", self.link()));
        instance["networkInterfaces"][0]["networkIP"] = json!("10.128.0.2");
        let access = &mut instance["networkInterfaces"][0]["accessConfigs"][0];
        if access["natIP"].is_null() {
            access["natIP"] = json!(ADDRESS);
        }
        let address = access["natIP"].clone();
        let public = "/networkInterfaces/0/accessConfigs/0/natIP";
        if (self.resources("instances")).any(|other| other.pointer(public) == Some(&address)) {
            let address = address.as_str().unwrap_or_default();
            return Err(invalid(&format!(
                "The IP address {address} is already being used by another resource."
            )));
        }
        let link = self.link();
        let attached = instance["disks"].as_array_mut().into_iter().flatten();
        for disk in attached.filter(|disk| disk["initializeParams"].is_object()) {
            let created = &disk["initializeParams"];
            let size = created["diskSizeGb"].as_str().unwrap_or("10").to_owned();
            let name = created["diskName"].as_str().unwrap_or_default().to_owned();
            disk["diskSizeGb"] = json!(size);
            disk["source"] = json!(format!("{link}/{scope}/disks/{name}"));
            let disk = json!({ "name": name, "sizeGb": size });
            let created = self.insert(scope, "disks", disk);
            if !created.status().is_success() {
                return Err(created);
            }
        }
        Ok(())
    }

    /// Deletes the resource `name` of `collection` in `scope`, unless another resource uses it.
    fn delete(&mut self, scope: &str, collection: &str, name: &str) -> http::Response<Bytes> {
        let Some(resource) = self.resource(collection, name) else {
            return absent(name);
        };
        let users = USES.iter().filter(|(_, _, used)| *used == collection);
        let user = users.into_iter().find_map(|(user, pointer, _)| {
            (self.resources(user)).find(|other| used(other, pointer) == Some(name))
        });
        if let Some(user) = user {
            return invalid(&format!(
                "The resource '{}' is already being used by '{}'",
                resource["selfLink"].as_str().unwrap_or_default(),
                user["selfLink"].as_str().unwrap_or_default()
            ));
        }
        let resources = self.compute.get_mut(collection);
        let deleted = resources.and_then(|resources| resources.remove(name));
        let attached = deleted.as_ref().map(|deleted| &deleted["disks"]);
        let attached = attached.and_then(Value::as_array).into_iter().flatten();
        let deleted = attached.filter(|disk| disk["autoDelete"] == json!(true));
        for disk in deleted.filter_map(|disk| disk["source"].as_str()) {
            self.delete(scope, "disks", last(disk));
        }
        self.started(scope)
    }

    fn storage(&mut self, request: &http::Request<Bytes>) -> http::Response<Bytes> {
        let path = request.uri().path().to_owned();
        let query: BTreeMap<String, String> =
            url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
                .into_owned()
                .collect();
        let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        match (request.method().clone(), segments.as_slice()) {
            (Method::GET, ["storage", "v1", "b"]) => {
                let items: Vec<&Value> = self.buckets.values().collect();
                let (items, next) = paged(&self.failures, request, items);
                answer(
                    StatusCode::OK,
                    &json!({ "kind": "storage#buckets", "items": items, "nextPageToken": next }),
                )
            }
            (Method::POST, ["storage", "v1", "b"]) => {
                let mut bucket = body(request);
                let name = bucket["name"].as_str().unwrap_or_default().to_owned();
                if self.buckets.contains_key(&name) || self.taken.contains(&name) {
                    return storage::conflict(&name);
                }
                if bucket["storageClass"].is_null() {
                    bucket["storageClass"] = json!("STANDARD");
                }
                let location = bucket["location"]
                    .as_str()
                    .unwrap_or_default()
                    .to_ascii_uppercase();
                bucket["location"] = json!(location);
                self.buckets.insert(name, bucket.clone());
                answer(StatusCode::OK, &bucket)
            }
            (Method::GET, ["storage", "v1", "b", name]) if self.taken.contains(*name) => {
                let message = "You do not have storage.buckets.get access to the bucket.";
                let error = json!({ "error": { "code": 403, "message": message } });
                answer(StatusCode::FORBIDDEN, &error)
            }
            (Method::GET, ["storage", "v1", "b", name]) => match self.buckets.get(*name) {
                Some(bucket) => answer(StatusCode::OK, bucket),
                None => absent(name),
            },
            (Method::DELETE, ["storage", "v1", "b", name])
                if self.objects.keys().any(|(bucket, _)| bucket == name) =>
            {
                let message = "The bucket you tried to delete is not empty.";
                let error = json!({ "error": { "code": 409, "message": message } });
                answer(StatusCode::CONFLICT, &error)
            }
            (Method::DELETE, ["storage", "v1", "b", name]) => match self.buckets.remove(*name) {
                Some(_) => {
                    self.folders.retain(|(bucket, _), _| bucket != name);
                    empty(StatusCode::NO_CONTENT)
                }
                None => absent(name),
            },
            (Method::PATCH, ["storage", "v1", "b", name]) => match self.buckets.get_mut(*name) {
                Some(bucket) => {
                    merge(bucket, body(request));
                    answer(StatusCode::OK, bucket)
                }
                None => absent(name),
            },
            (_, ["storage", "v1", "b", name, "managedFolders", rest @ ..]) => {
                self.managed_folders(request, name, rest)
            }
            (Method::DELETE, ["storage", "v1", "b", bucket, "o", object]) => {
                match self
                    .objects
                    .remove(&((*bucket).to_owned(), (*object).to_owned()))
                {
                    Some(_) => empty(StatusCode::NO_CONTENT),
                    None => absent(object),
                }
            }
            (Method::POST, ["upload", "storage", "v1", "b", bucket, "o"]) => {
                let mut free = (0_u32..).map(|id| id.to_string());
                let id = free.find(|id| !self.uploads.contains_key(id));
                let id = id.expect("an upload id is free");
                let object = query.get("name").cloned().unwrap_or_default();
                self.uploads
                    .insert(id.clone(), ((*bucket).to_owned(), object, Vec::new()));
                let session = format!(
                    "https://storage.googleapis.com/upload/storage/v1/b/{bucket}/o?uploadType=resumable&upload_id={id}"
                );
                let mut response = empty(StatusCode::OK);
                let location = session.parse().expect("a session is a header's value");
                response.headers_mut().insert(header::LOCATION, location);
                response
            }
            (Method::PUT, ["upload", "storage", "v1", "b", _, "o"]) => {
                let id = query.get("upload_id").cloned().unwrap_or_default();
                let range = request.headers().get(header::CONTENT_RANGE);
                let range = range
                    .and_then(|range| range.to_str().ok())
                    .unwrap_or_default()
                    .to_owned();
                let Some((bucket, object, mut bytes)) = self.uploads.remove(&id) else {
                    return absent(&id);
                };
                bytes.extend_from_slice(request.body());
                if range.ends_with("/*") {
                    let received = format!("bytes=0-{}", bytes.len() - 1);
                    self.uploads.insert(id, (bucket, object, bytes));
                    let mut response = empty(StatusCode::PERMANENT_REDIRECT);
                    response.headers_mut().insert(
                        header::RANGE,
                        received.parse().expect("a range is a header's value"),
                    );
                    return response;
                }
                self.objects.insert((bucket, object.clone()), bytes);
                answer(StatusCode::OK, &json!({ "name": object }))
            }
            (_, ["storage" | "upload", ..]) => absent(&path),
            _ => self.xml(request),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::request;

    fn acted(google: &mut StandIn, path: &str, body: &Value) -> StatusCode {
        let resources = [
            (
                "instances",
                json!({ "name": "web", "status": "RUNNING", "machineType": "e2-small" }),
            ),
            ("disks", json!({ "name": "web", "sizeGb": "20" })),
        ];
        for (collection, resource) in resources {
            let resources = google.compute.entry(collection.to_owned()).or_default();
            resources.entry("web".to_owned()).or_insert(resource);
        }
        let path = format!("zones/z/{path}");
        let action = request(Method::POST, "https://compute.googleapis.com/", "", body);
        google.compute(&action, &path).status()
    }

    #[test]
    fn a_machine_type_is_changed_only_while_the_instance_is_stopped() {
        let mut google = StandIn::default();
        let set = "instances/web/setMachineType";
        let large = json!({ "machineType": "zones/z/machineTypes/e2-large" });
        assert_eq!(acted(&mut google, set, &large), StatusCode::BAD_REQUEST);
        let stop = acted(&mut google, "instances/web/stop", &Value::Null);
        assert_eq!([stop, acted(&mut google, set, &large)], [StatusCode::OK; 2]);
        let start = acted(&mut google, "instances/web/start", &Value::Null);
        assert_eq!(start, StatusCode::OK);
        let instance = google.resource("instances", "web").expect("the instance");
        let link =
            "https://www.googleapis.com/compute/v1/projects/acme/zones/z/machineTypes/e2-large";
        assert_eq!(
            (&instance["machineType"], &instance["status"]),
            (&json!(link), &json!("RUNNING"))
        );
    }

    #[test]
    fn a_disk_is_never_made_smaller() {
        let mut google = StandIn::default();
        let table = [("10", false), ("20", true), ("30", true)];
        for (gib, resized) in table {
            let status = acted(&mut google, "disks/web/resize", &json!({ "sizeGb": gib }));
            assert_eq!(status.is_success(), resized, "{gib} GiB");
        }
        let disk = google.resource("disks", "web").expect("the disk");
        assert_eq!(disk["sizeGb"], json!("30"));
    }

    #[test]
    fn a_disks_resource_policies_are_added_and_removed() {
        let mut google = StandIn::default();
        let policies = |names: &[&str]| json!({ "resourcePolicies": names });
        let actions = [
            (
                "addResourcePolicies",
                policies(&["a", "b"]),
                json!(["a", "b"]),
            ),
            ("addResourcePolicies", policies(&["b"]), json!(["a", "b"])),
            ("removeResourcePolicies", policies(&["a"]), json!(["b"])),
        ];
        for (action, body, kept) in actions {
            let status = acted(&mut google, &format!("disks/web/{action}"), &body);
            assert_eq!(status, StatusCode::OK);
            let disk = google.resource("disks", "web").expect("the disk");
            assert_eq!(disk["resourcePolicies"], kept);
        }
    }
}
