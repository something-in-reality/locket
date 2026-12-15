//! Stand-ins for the vendors that the providers call. [`Cloudflare`], [`Google`] and [`Github`]
//! serve their APIs from an in-memory account, and accept only requests that carry the account's
//! token ([`tokens`]). This module also builds the image a machine is created from, and reads a
//! machine's credential from its disk.

use std::collections::BTreeMap;
use std::io::{Cursor, Read as _};
use std::net::IpAddr;
use std::path::Path;
use std::time::Duration;

use bytes::Bytes;
use http::{Method, StatusCode, header};
use schema::Name;
use serde_json::{Value, json};

mod google;

/// The zone in the Cloudflare account.
pub const ZONE: &str = "example.org";

/// The Google Cloud project.
pub const PROJECT: &str = "acme";

/// The Google Cloud project's number, which IAM uses to name it.
pub(crate) const NUMBER: &str = "123456789";

/// The Cloudflare account's API token.
const CLOUDFLARE_TOKEN: &str = "cloudflare-token";

/// The GitHub account's token.
const GITHUB_TOKEN: &str = "github-token";

/// The endpoint at which Google exchanges a service account's assertion for an access token.
const TOKEN_URI: &str = "https://oauth2.googleapis.com/token";

/// Returns the email of the test's service account, which its key asserts.
pub(crate) fn service_account() -> String {
    format!("locket@{PROJECT}.iam.gserviceaccount.com")
}

/// Returns each vendor's token, as stored in its `accounts/<vendor>/token.secret`, for each
/// vendor that has an account in the locket's directory `files`. The tokens are Cloudflare's and
/// GitHub's API tokens, and the key of Google's service account in the format Google writes.
pub(crate) fn tokens(files: &Path) -> BTreeMap<Name, String> {
    let google = json!({
        "type": "service_account",
        "client_email": service_account(),
        "private_key": SERVICE_ACCOUNT_KEY,
        "token_uri": TOKEN_URI,
    });
    let tokens = [
        ("cloudflare", CLOUDFLARE_TOKEN.to_owned()),
        ("google-cloud", google.to_string()),
        ("github", GITHUB_TOKEN.to_owned()),
    ];
    let held = tokens
        .into_iter()
        .filter(|(vendor, _)| files.join("accounts").join(vendor).is_dir());
    held.map(|(vendor, token)| (Name::from_static(vendor), token))
        .collect()
}

/// Returns the bearer token of `request`, or `None` if it has none.
pub(crate) fn bearer(request: &http::Request<Bytes>) -> Option<&str> {
    let authorization = request.headers().get(header::AUTHORIZATION)?;
    authorization.to_str().ok()?.strip_prefix("Bearer ")
}

/// The address Compute Engine assigns an instance.
pub(crate) const ADDRESS: &str = "203.0.113.7";

/// The private key of the test's service account, generated only for the tests.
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

/// The size of the image's disk.
pub(crate) const DISK: usize = 4 << 20;

/// Returns a response with `status` and the body `body`.
pub(crate) fn answer(status: StatusCode, body: &Value) -> http::Response<Bytes> {
    let mut response = http::Response::new(Bytes::from(body.to_string()));
    *response.status_mut() = status;
    response
}

/// Returns a response with `status` and no body.
pub(crate) fn empty(status: StatusCode) -> http::Response<Bytes> {
    let mut response = http::Response::new(Bytes::new());
    *response.status_mut() = status;
    response
}

/// Returns the body of `request` as JSON, or null if it is not JSON.
pub(crate) fn body(request: &http::Request<Bytes>) -> Value {
    serde_json::from_slice(request.body()).unwrap_or_default()
}

/// A Cloudflare account.
///
/// It contains the zones by id, with [`ZONE`] as `z1`; their records, each with its zone's id;
/// the settings and bot management of [`ZONE`]; and each request received, with the body of each
/// write.
#[derive(Debug)]
pub struct Cloudflare {
    /// Each zone's id and name.
    pub zones: Vec<(String, String)>,
    /// Each record, in the form the API returns.
    pub records: Vec<Value>,
    /// The zone's settings, by id.
    pub settings: BTreeMap<String, Value>,
    /// The zone's bot management.
    pub bot_management: Value,
    /// The number of the next record created.
    pub next: u64,
    /// Each request received, as its method and path.
    pub requests: Vec<(Method, String)>,
    /// The body of each write, in order.
    pub bodies: Vec<Value>,
}

impl Default for Cloudflare {
    fn default() -> Cloudflare {
        Cloudflare {
            zones: vec![("z1".into(), ZONE.into())],
            records: Vec::new(),
            settings: BTreeMap::new(),
            bot_management: json!({}),
            next: 0,
            requests: Vec::new(),
            bodies: Vec::new(),
        }
    }
}

impl Cloudflare {
    /// Adds a record to [`ZONE`] with the comment `comment`.
    pub fn hold(&mut self, kind: &str, name: &str, content: &str, comment: Option<&str>) {
        self.next += 1;
        let id = format!("r{}", self.next);
        let record = json!({ "id": id, "zone_id": "z1", "type": kind, "name": name, "content": content, "ttl": 1, "comment": comment });
        self.records.push(record);
    }

    /// Responds to `request` as Cloudflare's API does.
    pub(crate) fn answer(&mut self, request: &http::Request<Bytes>) -> http::Response<Bytes> {
        let path = request
            .uri()
            .path()
            .trim_start_matches("/client/v4/")
            .to_owned();
        self.requests.push((request.method().clone(), path.clone()));
        if request.method() != Method::GET {
            self.bodies.push(body(request));
        }
        if bearer(request) != Some(CLOUDFLARE_TOKEN) {
            let errors = json!([{ "code": 10000, "message": "Authentication error" }]);
            let refused = json!({ "success": false, "errors": errors, "result": null });
            return answer(StatusCode::UNAUTHORIZED, &refused);
        }
        let named =
            url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
                .find(|(key, _)| key == "name")
                .map(|(_, name)| name.into_owned());
        let ok = |result: Value| {
            answer(
                StatusCode::OK,
                &json!({ "success": true, "errors": [], "result": result }),
            )
        };
        let list = |result: Vec<Value>| {
            let body = json!({ "success": true, "errors": [], "result": result, "result_info": { "total_pages": 1 } });
            answer(StatusCode::OK, &body)
        };
        let segments: Vec<&str> = path.split('/').collect();
        let held = |zone: &str| self.zones.iter().any(|(id, _)| id == zone);
        match (request.method().clone(), segments.as_slice()) {
            (Method::GET, ["zones"]) => list(
                self.zones
                    .iter()
                    .filter(|(_, name)| named.as_ref().is_none_or(|named| named == name))
                    .map(|(id, name)| json!({ "id": id, "name": name }))
                    .collect(),
            ),
            (Method::GET, ["zones", "z1", "settings"]) => list(
                self.settings
                    .iter()
                    .map(|(id, value)| json!({ "id": id, "value": value, "editable": true }))
                    .collect(),
            ),
            (Method::GET, ["zones", "z1", "settings", id]) => match self.settings.get(*id) {
                Some(value) => ok(json!({ "id": id, "value": value })),
                None => answer(
                    StatusCode::NOT_FOUND,
                    &json!({ "errors": [{ "code": 1003, "message": "Invalid or missing zone setting" }] }),
                ),
            },
            (Method::PATCH, ["zones", "z1", "settings", id]) => {
                let value = body(request)["value"].clone();
                self.settings.insert((*id).to_owned(), value.clone());
                ok(json!({ "id": id, "value": value }))
            }
            (Method::GET, ["zones", "z1", "bot_management"]) => ok(self.bot_management.clone()),
            (Method::PUT, ["zones", "z1", "bot_management"]) => {
                if let (Some(held), Value::Object(fields)) =
                    (self.bot_management.as_object_mut(), body(request))
                {
                    held.extend(fields);
                }
                ok(self.bot_management.clone())
            }
            (Method::GET, ["zones", zone, "dns_records"]) if held(zone) => list(
                self.records
                    .iter()
                    .filter(|record| record["zone_id"] == *zone)
                    .cloned()
                    .collect(),
            ),
            (Method::POST, ["zones", zone, "dns_records"]) if held(zone) => {
                let written = body(request);
                self.next += 1;
                let mut record = written.clone();
                record["id"] = json!(format!("r{}", self.next));
                record["zone_id"] = json!(zone);
                self.records.push(record.clone());
                ok(record)
            }
            (Method::PATCH, ["zones", zone, "dns_records", id]) => {
                let written = body(request);
                let found = self
                    .records
                    .iter_mut()
                    .find(|record| record["id"] == *id && record["zone_id"] == *zone);
                match found {
                    Some(record) => {
                        let (id, zone) = (record["id"].clone(), record["zone_id"].clone());
                        *record = written;
                        record["id"] = id;
                        record["zone_id"] = zone;
                        ok(record.clone())
                    }
                    None => answer(
                        StatusCode::NOT_FOUND,
                        &json!({ "errors": [{ "code": 81044, "message": "Record does not exist." }] }),
                    ),
                }
            }
            (Method::DELETE, ["zones", zone, "dns_records", id]) => {
                self.records
                    .retain(|record| record["id"] != *id || record["zone_id"] != *zone);
                ok(json!({ "id": id }))
            }
            _ => answer(
                StatusCode::NOT_FOUND,
                &json!({ "errors": [{ "code": 7003, "message": "No route for that URI" }] }),
            ),
        }
    }

    /// Returns each request that is not a read.
    pub fn writes(&self) -> Vec<(Method, String)> {
        self.requests
            .iter()
            .filter(|(method, _)| method != Method::GET)
            .cloned()
            .collect()
    }
}

impl Google {
    /// Returns each request to Compute Engine's API that is not a read.
    #[must_use]
    pub fn writes(&self) -> Vec<(Method, String)> {
        self.requests
            .iter()
            .filter(|(method, _)| method != Method::GET)
            .cloned()
            .collect()
    }
}

/// A Google Cloud project.
///
/// It contains, by name, the instances, their disks, and the project's resource policies,
/// networks, firewall rules, addresses, images and buckets; each bucket's IAM policy; the objects
/// by bucket and name; the uploads in progress and the completed uploads; the workload identity
/// pools and their providers; and each access token issued. It also records each request to
/// Compute Engine's API by its path below the project, the rows the billing export returns for a
/// query, and each query received.
#[derive(Debug, Default)]
pub struct Google {
    /// Each instance, by name.
    pub instances: BTreeMap<String, Value>,
    /// Each disk, by name.
    pub disks: BTreeMap<String, Value>,
    /// Each resource policy, by name.
    pub policies: BTreeMap<String, Value>,
    /// Each request received, as its method and path.
    pub requests: Vec<(Method, String)>,
    /// Each network, by name.
    pub networks: BTreeMap<String, Value>,
    /// Each firewall rule, by name.
    pub firewalls: BTreeMap<String, Value>,
    /// Each address, by name.
    pub addresses: BTreeMap<String, Value>,
    /// The number of addresses reserved.
    pub reserved: u8,
    /// The number of times Resource Manager was asked for the project's number.
    pub numbered: usize,
    /// Each image, by name.
    pub images: BTreeMap<String, Value>,
    /// Each bucket, by name.
    pub buckets: BTreeMap<String, Value>,
    /// Each bucket's IAM policy, if one is set, by the bucket's name.
    pub iam: BTreeMap<String, Value>,
    /// Each object, by its bucket and name.
    pub objects: BTreeMap<(String, String), Vec<u8>>,
    /// Each upload in progress, as its bucket, its name and the bytes received so far.
    pub uploads: BTreeMap<String, (String, String, Vec<u8>)>,
    /// Each completed upload, as its name and bytes.
    pub uploaded: Vec<(String, Vec<u8>)>,
    /// The parts of each multipart XML API upload in progress, by upload id and part number.
    pub(crate) parts: BTreeMap<String, BTreeMap<u32, Vec<u8>>>,
    /// Each workload identity pool, by its id.
    pub pools: BTreeMap<String, Value>,
    /// Each provider of a pool, by the pool's id and the provider's id.
    pub providers: BTreeMap<(String, String), Value>,
    /// Each access token issued by the OAuth 2.0 token endpoint or the Security Token Service,
    /// with the principal it was issued to.
    pub(crate) tokens: BTreeMap<String, String>,
    /// The rows the billing export returns for a query.
    pub rows: Vec<Value>,
    /// Each query received by the billing export.
    pub queries: Vec<(String, Value)>,
}

/// Returns Compute Engine's response for a completed operation.
pub(crate) fn done() -> http::Response<Bytes> {
    let link = format!(
        "https://compute.googleapis.com/compute/v1/projects/{PROJECT}/global/operations/operation-1"
    );
    answer(
        StatusCode::OK,
        &json!({ "kind": "compute#operation", "status": "DONE", "selfLink": link }),
    )
}

/// Returns Compute Engine's aggregated list of `values` as `kind`, each under the scope named by
/// its link field `scope` (such as `zone`).
fn aggregated(values: &BTreeMap<String, Value>, scope: &str, kind: &str) -> http::Response<Bytes> {
    let mut scopes: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for value in values.values() {
        let name = last(value[scope].as_str().unwrap_or_default());
        let held = scopes.entry(format!("{scope}s/{name}")).or_default();
        held.push(value.clone());
    }
    let items: BTreeMap<String, Value> = scopes
        .into_iter()
        .map(|(scope, values)| (scope, json!({ kind: values })))
        .collect();
    answer(StatusCode::OK, &json!({ "items": items }))
}

/// Returns the last segment of `link`.
fn last(link: &str) -> &str {
    link.rsplit('/').next().unwrap_or(link)
}

/// Returns a resource policy's path below its project, `regions/<region>/resourcePolicies/<name>`,
/// from a link to the policy.
fn policy_path(link: &str) -> &str {
    link.find("regions/").map_or(link, |start| &link[start..])
}

/// Returns Compute Engine's response for an invalid request, with `message`.
fn invalid(message: &str) -> http::Response<Bytes> {
    answer(
        StatusCode::BAD_REQUEST,
        &json!({ "error": { "code": 400, "message": message } }),
    )
}

/// Returns Google's response for a missing resource `what`.
pub(crate) fn absent(what: &str) -> http::Response<Bytes> {
    answer(
        StatusCode::NOT_FOUND,
        &json!({ "error": { "code": 404, "message": format!("{what} was not found") } }),
    )
}

impl Google {
    /// Returns the raw disk that the boot disk of `instance` is created from: the disk in the
    /// archive from which its image was imported. Returns `None` if the instance, its image or
    /// the archive does not exist.
    pub(crate) fn boot(&self, instance: &str) -> Option<Vec<u8>> {
        let disks = self.instances.get(instance)?["disks"].as_array()?;
        let boot = disks.iter().find(|disk| disk["boot"] == json!(true))?;
        let image = last(boot["initializeParams"]["sourceImage"].as_str()?);
        let source = self.images.get(image)?["rawDisk"]["source"].as_str()?;
        let source = source.strip_prefix("https://storage.googleapis.com/")?;
        let (bucket, object) = source.split_once('/')?;
        let archive = self.objects.get(&(bucket.to_owned(), object.to_owned()))?;
        Some(staged(archive, DISK))
    }

    /// Returns the public address of the instance `instance`, or `None` if it has none.
    #[must_use]
    pub fn address(&self, instance: &str) -> Option<IpAddr> {
        let instance = self.instances.get(instance)?;
        let address = &instance["networkInterfaces"][0]["accessConfigs"][0]["natIP"];
        address.as_str()?.parse().ok()
    }

    /// Responds to `request` as Google's APIs do at `now`, measured from the Unix epoch.
    ///
    /// The OAuth 2.0 token endpoint, the Security Token Service, Cloud Storage's XML API and a
    /// resumable upload session (whose URI is its credential) each authenticate a request in
    /// their own way. Every other API accepts only a request that carries an access token of the
    /// service account.
    pub(crate) fn answer(
        &mut self,
        request: &http::Request<Bytes>,
        now: Duration,
    ) -> http::Response<Bytes> {
        let (host, path) = (
            request.uri().host().unwrap_or_default(),
            request.uri().path(),
        );
        let method = request.method().clone();
        let compute = format!("/compute/v1/projects/{PROJECT}/");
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
            .is_some_and(|principal| *principal == google::service_account_principal());
        if (json_api || !federated.contains(&host)) && !authorized {
            return google::unauthenticated();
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
                self.compute(&method, &path, body(request))
            }
            "bigquery.googleapis.com" => self.bigquery(request),
            "cloudresourcemanager.googleapis.com" if path == format!("/v3/projects/{PROJECT}") => {
                self.numbered += 1;
                answer(
                    StatusCode::OK,
                    &json!({ "name": format!("projects/{NUMBER}"), "projectId": PROJECT }),
                )
            }
            "cloudresourcemanager.googleapis.com" => absent(path),
            "iam.googleapis.com" => self.iam(request),
            "sts.googleapis.com" => self.exchange(request),
            _ => self.storage(request),
        }
    }

    /// Responds to a request to Compute Engine's API for `path`, relative to the project.
    fn compute(&mut self, method: &Method, path: &str, body: Value) -> http::Response<Bytes> {
        self.requests.push((method.clone(), path.to_owned()));
        let segments: Vec<&str> = path.split('/').collect();
        let items = |values: &BTreeMap<String, Value>| json!({ "items": values.values().collect::<Vec<_>>() });
        let link = format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}");
        match (method.clone(), segments.as_slice()) {
            (Method::GET, ["aggregated", "instances"]) => {
                aggregated(&self.instances, "zone", "instances")
            }
            (Method::POST, ["zones", zone, "instances"]) => {
                let mut instance = body;
                let name = instance["name"].as_str().unwrap_or_default().to_owned();
                let network = instance["networkInterfaces"][0]["network"].as_str();
                let network = last(network.unwrap_or_default()).to_owned();
                if !self.networks.contains_key(&network) {
                    return absent(&format!("network {network}"));
                }
                instance["zone"] = json!(format!("{link}/zones/{zone}"));
                instance["machineType"] = json!(format!(
                    "{link}/{}",
                    instance["machineType"].as_str().unwrap_or_default()
                ));
                let mut made = Vec::new();
                if let Some(disks) = instance["disks"].as_array_mut() {
                    for disk in disks {
                        let size = disk["initializeParams"]["diskSizeGb"].as_str();
                        let size = size.unwrap_or("10").to_owned();
                        let named = disk["initializeParams"]["diskName"].as_str();
                        let named = named.unwrap_or_default().to_owned();
                        let source = format!("{link}/zones/{zone}/disks/{named}");
                        disk["diskSizeGb"] = json!(size);
                        disk["source"] = json!(source);
                        made.push(json!({
                            "name": named, "zone": format!("{link}/zones/{zone}"),
                            "sizeGb": size, "selfLink": source, "resourcePolicies": [],
                        }));
                    }
                }
                instance["networkInterfaces"][0]["networkIP"] = json!("10.128.0.2");
                let access = &mut instance["networkInterfaces"][0]["accessConfigs"][0];
                if access["natIP"].is_null() {
                    access["natIP"] = json!(ADDRESS);
                }
                let address = access["natIP"].clone();
                let held = |other: &Value| {
                    other["networkInterfaces"][0]["accessConfigs"][0]["natIP"] == address
                };
                if self.instances.values().any(held) {
                    let message = format!(
                        "The IP address {} is already being used by another resource.",
                        address.as_str().unwrap_or_default()
                    );
                    return answer(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": { "code": 400, "message": message } }),
                    );
                }
                self.instances.insert(name, instance);
                for disk in made {
                    let named = disk["name"].as_str().unwrap_or_default().to_owned();
                    self.disks.insert(named, disk);
                }
                done()
            }
            (Method::GET, ["aggregated", "disks"]) => aggregated(&self.disks, "zone", "disks"),
            (Method::GET, ["zones", _, "disks", name]) => match self.disks.get(*name) {
                Some(disk) => answer(StatusCode::OK, disk),
                None => absent(name),
            },
            (Method::POST, ["zones", _, "disks", name, "resize"]) => {
                let size = body["sizeGb"].clone();
                let Some(disk) = self.disks.get_mut(*name) else {
                    return absent(name);
                };
                disk["sizeGb"] = size.clone();
                let source = disk["selfLink"].clone();
                let attached = self
                    .instances
                    .values_mut()
                    .filter_map(|instance| instance["disks"].as_array_mut())
                    .flatten()
                    .filter(|attached| attached["source"] == source);
                for attached in attached {
                    attached["diskSizeGb"] = size.clone();
                }
                done()
            }
            (Method::POST, ["zones", _, "disks", name, change]) => {
                let Some(disk) = self.disks.get_mut(*name) else {
                    return absent(name);
                };
                let named: Vec<String> = body["resourcePolicies"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|policy| Some(policy_path(policy.as_str()?).to_owned()))
                    .collect();
                let held = disk["resourcePolicies"].as_array_mut();
                let Some(held) = held else {
                    return absent(name);
                };
                match *change {
                    "addResourcePolicies" => {
                        held.extend(named.iter().map(|path| json!(format!("{link}/{path}"))));
                    }
                    "removeResourcePolicies" => held.retain(|policy| {
                        let path = policy_path(policy.as_str().unwrap_or_default());
                        !named.iter().any(|named| named == path)
                    }),
                    _ => return absent(change),
                }
                done()
            }
            (Method::GET, ["aggregated", "resourcePolicies"]) => {
                aggregated(&self.policies, "region", "resourcePolicies")
            }
            (Method::POST, ["regions", region, "resourcePolicies"]) => {
                let mut policy = body;
                let name = policy["name"].as_str().unwrap_or_default().to_owned();
                policy["region"] = json!(format!("{link}/regions/{region}"));
                policy["selfLink"] =
                    json!(format!("{link}/regions/{region}/resourcePolicies/{name}"));
                policy["status"] = json!("READY");
                self.policies.insert(name, policy);
                done()
            }
            (Method::GET, ["regions", _, "resourcePolicies", name]) => {
                match self.policies.get(*name) {
                    Some(policy) => answer(StatusCode::OK, policy),
                    None => absent(name),
                }
            }
            (Method::PATCH, ["regions", _, "resourcePolicies", name]) => {
                let Some(policy) = self.policies.get_mut(*name) else {
                    return absent(name);
                };
                let changed = &body["snapshotSchedulePolicy"];
                for field in ["schedule", "retentionPolicy"] {
                    if !changed[field].is_null() {
                        policy["snapshotSchedulePolicy"][field] = changed[field].clone();
                    }
                }
                done()
            }
            (Method::DELETE, ["regions", region, "resourcePolicies", name]) => {
                let path = format!("regions/{region}/resourcePolicies/{name}");
                let user = self.disks.values().find(|disk| {
                    let policies = disk["resourcePolicies"].as_array().into_iter().flatten();
                    policies
                        .filter_map(Value::as_str)
                        .any(|policy| policy_path(policy) == path)
                });
                if let Some(user) = user {
                    let message = format!(
                        "The resource_policy resource '{path}' is already being used by '{}'",
                        user["selfLink"].as_str().unwrap_or_default()
                    );
                    return answer(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": { "code": 400, "message": message } }),
                    );
                }
                match self.policies.remove(*name) {
                    Some(_) => done(),
                    None => absent(name),
                }
            }
            (Method::GET, ["aggregated", "addresses"]) => {
                aggregated(&self.addresses, "region", "addresses")
            }
            (Method::POST, ["regions", region, "addresses"]) => {
                let mut address = body;
                let name = address["name"].as_str().unwrap_or_default().to_owned();
                address["region"] = json!(format!("{link}/regions/{region}"));
                address["address"] = json!(format!("203.0.113.{}", 7 + self.reserved));
                address["status"] = json!("RESERVED");
                self.reserved += 1;
                self.addresses.insert(name, address);
                done()
            }
            (Method::GET, ["regions", _, "addresses", name]) => match self.addresses.get(*name) {
                Some(address) => answer(StatusCode::OK, address),
                None => absent(name),
            },
            (Method::DELETE, ["regions", _, "addresses", name]) => {
                match self.addresses.remove(*name) {
                    Some(_) => done(),
                    None => absent(name),
                }
            }
            (Method::GET, ["zones", _, "instances", name]) => match self.instances.get(*name) {
                Some(instance) => answer(StatusCode::OK, instance),
                None => absent(name),
            },
            (Method::DELETE, ["zones", _, "instances", name]) => {
                let Some(instance) = self.instances.remove(*name) else {
                    return absent(name);
                };
                let attached = instance["disks"].as_array().cloned().unwrap_or_default();
                let deleted = attached
                    .iter()
                    .filter(|attached| attached["autoDelete"] == json!(true))
                    .filter_map(|attached| Some(last(attached["source"].as_str()?).to_owned()));
                for disk in deleted.collect::<Vec<_>>() {
                    self.disks.remove(&disk);
                }
                done()
            }
            (Method::GET, ["global", "images"]) => answer(StatusCode::OK, &items(&self.images)),
            (Method::POST, ["global", "images"]) => {
                let mut image = body;
                image["status"] = json!("READY");
                let name = image["name"].as_str().unwrap_or_default().to_owned();
                self.images.insert(name, image);
                done()
            }
            (Method::DELETE, ["global", "images", name]) => match self.images.remove(*name) {
                Some(_) => done(),
                None => absent(name),
            },
            (Method::GET, ["global", "networks"]) => answer(StatusCode::OK, &items(&self.networks)),
            (Method::GET, ["global", "networks", name]) => match self.networks.get(*name) {
                Some(network) => answer(StatusCode::OK, network),
                None => absent(name),
            },
            (Method::POST, ["global", "networks"]) => {
                let name = body["name"].as_str().unwrap_or_default().to_owned();
                self.networks.insert(name, body);
                done()
            }
            (Method::DELETE, ["global", "networks", name]) => {
                let on = |network: &Value| last(network.as_str().unwrap_or_default()) == *name;
                let interface = |instance: &Value| on(&instance["networkInterfaces"][0]["network"]);
                let used = self.instances.values().any(interface)
                    || self.firewalls.values().any(|rule| on(&rule["network"]));
                if used {
                    return invalid(&format!(
                        "The network resource 'projects/{PROJECT}/global/networks/{name}' is already being used"
                    ));
                }
                match self.networks.remove(*name) {
                    Some(_) => done(),
                    None => absent(name),
                }
            }
            (Method::GET, ["global", "firewalls"]) => {
                answer(StatusCode::OK, &items(&self.firewalls))
            }
            (Method::GET, ["global", "firewalls", name]) => match self.firewalls.get(*name) {
                Some(rule) => answer(StatusCode::OK, rule),
                None => absent(name),
            },
            (Method::POST, ["global", "firewalls"]) => {
                let name = body["name"].as_str().unwrap_or_default().to_owned();
                let network = last(body["network"].as_str().unwrap_or_default()).to_owned();
                if !self.networks.contains_key(&network) {
                    return absent(&format!("network {network}"));
                }
                self.firewalls.insert(name, body);
                done()
            }
            (Method::PATCH, ["global", "firewalls", name]) => {
                self.firewalls.insert((*name).to_owned(), body);
                done()
            }
            (Method::DELETE, ["global", "firewalls", name]) => match self.firewalls.remove(*name) {
                Some(_) => done(),
                None => absent(name),
            },
            _ => absent(path),
        }
    }

    /// Responds to a request to BigQuery's API. A query returns a job that is not yet complete;
    /// a request for its results then returns the billing export's rows.
    fn bigquery(&mut self, request: &http::Request<Bytes>) -> http::Response<Bytes> {
        let path = request.uri().path().to_owned();
        let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        match (request.method().clone(), segments.as_slice()) {
            (Method::POST, ["bigquery", "v2", "projects", project, "queries"]) => {
                self.queries.push(((*project).to_owned(), body(request)));
                let job = json!({ "projectId": project, "jobId": "job_1", "location": "EU" });
                answer(
                    StatusCode::OK,
                    &json!({ "jobReference": job, "jobComplete": false }),
                )
            }
            (Method::GET, ["bigquery", "v2", "projects", _, "queries", "job_1"]) => answer(
                StatusCode::OK,
                &json!({ "jobComplete": true, "rows": self.rows }),
            ),
            _ => absent(&path),
        }
    }

    /// Responds to a request to Cloud Storage's APIs.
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
                answer(
                    StatusCode::OK,
                    &json!({ "kind": "storage#buckets", "items": items }),
                )
            }
            (Method::POST, ["storage", "v1", "b"]) => {
                let mut bucket = body(request);
                let name = bucket["name"].as_str().unwrap_or_default().to_owned();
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
            (Method::GET, ["storage", "v1", "b", name]) => match self.buckets.get(*name) {
                Some(bucket) => answer(StatusCode::OK, bucket),
                None => absent(name),
            },
            (Method::DELETE, ["storage", "v1", "b", name]) => match self.buckets.remove(*name) {
                Some(_) => {
                    self.iam.remove(*name);
                    empty(StatusCode::NO_CONTENT)
                }
                None => absent(name),
            },
            (Method::GET, ["storage", "v1", "b", name, "iam"])
                if self.buckets.contains_key(*name) =>
            {
                answer(StatusCode::OK, &self.policy(name))
            }
            (Method::PUT, ["storage", "v1", "b", name, "iam"])
                if self.buckets.contains_key(*name) =>
            {
                let policy = body(request);
                self.iam.insert((*name).to_owned(), policy.clone());
                answer(StatusCode::OK, &policy)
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
                let id = (self.uploads.len() + self.uploaded.len()).to_string();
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
                    let held = format!("bytes=0-{}", bytes.len() - 1);
                    self.uploads.insert(id, (bucket, object, bytes));
                    let mut response = empty(StatusCode::PERMANENT_REDIRECT);
                    response.headers_mut().insert(
                        header::RANGE,
                        held.parse().expect("a range is a header's value"),
                    );
                    return response;
                }
                self.uploaded.push((object.clone(), bytes.clone()));
                self.objects.insert((bucket, object.clone()), bytes);
                answer(StatusCode::OK, &json!({ "name": object }))
            }
            (_, ["storage" | "upload", ..]) => absent(&path),
            _ => self.xml(request),
        }
    }
}

/// The GitHub organization used by the tests.
pub const OWNER: &str = "example";

/// A GitHub account: the organization [`OWNER`] with its settings, its members and invitations
/// by login with their roles, and its repositories by name. It also records each request
/// received.
#[derive(Debug)]
pub struct Github {
    /// The organization's settings.
    pub organization: Value,
    /// Each member's role, by login.
    pub members: BTreeMap<String, String>,
    /// Each invitation's role, by login.
    pub invitations: BTreeMap<String, String>,
    /// Each repository, by name.
    pub repositories: BTreeMap<String, Value>,
    /// Each request received, as its method and path.
    pub requests: Vec<(Method, String)>,
}

impl Default for Github {
    fn default() -> Github {
        Github {
            organization: json!({
                "login": OWNER, "id": 1, "name": "Example", "blog": "", "description": null,
                "has_organization_projects": true, "has_repository_projects": true,
                "members_can_create_repositories": true, "plan": { "name": "free" },
            }),
            members: BTreeMap::new(),
            invitations: BTreeMap::new(),
            repositories: BTreeMap::new(),
            requests: Vec::new(),
        }
    }
}

/// Returns GitHub's response for a missing resource.
fn missing() -> http::Response<Bytes> {
    answer(StatusCode::NOT_FOUND, &json!({ "message": "Not Found" }))
}

impl Github {
    /// Adds the repository `name`, archived if `archived` is true.
    pub fn hold(&mut self, name: &str, archived: bool) {
        let repository = json!({
            "id": self.repositories.len() + 1, "name": name, "private": false,
            "visibility": "public", "description": null, "has_issues": true,
            "has_projects": true, "has_wiki": true, "archived": archived,
        });
        self.repositories.insert(name.to_owned(), repository);
    }

    /// Responds to `request` as GitHub's REST API does.
    pub(crate) fn answer(&mut self, request: &http::Request<Bytes>) -> http::Response<Bytes> {
        let path = request.uri().path().trim_start_matches('/').to_owned();
        let method = request.method().clone();
        self.requests.push((method.clone(), path.clone()));
        let query: BTreeMap<String, String> =
            url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
                .into_owned()
                .collect();
        if bearer(request) != Some(GITHUB_TOKEN) {
            let refused = json!({
                "message": "Bad credentials",
                "documentation_url": "https://docs.github.com/rest",
                "status": "401",
            });
            return answer(StatusCode::UNAUTHORIZED, &refused);
        }
        let segments: Vec<&str> = path.split('/').collect();
        let ok = |value: &Value| answer(StatusCode::OK, value);
        match (method, segments.as_slice()) {
            (Method::GET, ["users", OWNER]) => {
                ok(&json!({ "login": OWNER, "type": "Organization" }))
            }
            (Method::GET, ["users", _]) => missing(),
            (Method::GET, ["orgs", OWNER]) => ok(&self.organization),
            (Method::PATCH, ["orgs", OWNER]) => {
                if let (Some(held), Value::Object(fields)) =
                    (self.organization.as_object_mut(), body(request))
                {
                    held.extend(fields);
                }
                ok(&self.organization)
            }
            (Method::GET, ["orgs", OWNER, "members"]) => {
                let role = query.get("role").cloned().unwrap_or_default();
                let members: Vec<Value> = (self.members.iter())
                    .filter(|(_, held)| **held == role)
                    .map(|(login, _)| json!({ "login": login, "type": "User" }))
                    .collect();
                ok(&json!(members))
            }
            (Method::GET, ["orgs", OWNER, "memberships", user]) => {
                let active = self.members.get(*user).map(|role| (role, "active"));
                let pending = self.invitations.get(*user).map(|role| (role, "pending"));
                match active.or(pending) {
                    Some((role, state)) => ok(&json!({ "role": role, "state": state })),
                    None => missing(),
                }
            }
            (Method::PUT, ["orgs", OWNER, "memberships", user]) => {
                let role = body(request)["role"]
                    .as_str()
                    .unwrap_or("member")
                    .to_owned();
                let state = match self.members.get_mut(*user) {
                    Some(held) => {
                        held.clone_from(&role);
                        "active"
                    }
                    None => {
                        self.invitations.insert((*user).to_owned(), role.clone());
                        "pending"
                    }
                };
                ok(&json!({ "role": role, "state": state }))
            }
            (Method::DELETE, ["orgs", OWNER, "memberships", user]) => {
                let held = self
                    .members
                    .remove(*user)
                    .or(self.invitations.remove(*user));
                match held {
                    Some(_) => empty(StatusCode::NO_CONTENT),
                    None => missing(),
                }
            }
            (Method::GET, ["orgs", OWNER, "repos"]) => {
                ok(&json!(self.repositories.values().collect::<Vec<_>>()))
            }
            (Method::POST, ["orgs", OWNER, "repos"]) => {
                let name = body(request)["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                self.hold(&name, false);
                let repository = self.repositories.get_mut(&name).expect("held");
                repository["private"] = json!(true);
                repository["visibility"] = json!("private");
                let repository = repository.clone();
                answer(StatusCode::CREATED, &repository)
            }
            (Method::GET, ["repos", OWNER, name]) => match self.repositories.get(*name) {
                Some(repository) => ok(repository),
                None => missing(),
            },
            (Method::DELETE, ["repos", OWNER, name]) => match self.repositories.remove(*name) {
                Some(_) => empty(StatusCode::NO_CONTENT),
                None => missing(),
            },
            (Method::PATCH, ["repos", OWNER, name]) => {
                let Some(repository) = self.repositories.get_mut(*name) else {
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
                if let Some(held) = repository.as_object_mut() {
                    held.extend(fields);
                }
                ok(repository)
            }
            _ => missing(),
        }
    }

    /// Returns each request that is not a read.
    pub fn writes(&self) -> Vec<(Method, String)> {
        self.requests
            .iter()
            .filter(|(method, _)| method != Method::GET)
            .cloned()
            .collect()
    }
}

/// Returns a zstd frame of `disk` in raw blocks that declares its content size, in the same
/// format as an image.
pub(crate) fn frame(disk: &[u8]) -> Vec<u8> {
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0xe0];
    frame.extend((disk.len() as u64).to_le_bytes());
    let blocks: Vec<&[u8]> = disk.chunks(1 << 16).collect();
    for (at, block) in blocks.iter().enumerate() {
        let last = u32::from(at + 1 == blocks.len());
        let header = last | ((block.len() as u32) << 3);
        frame.extend(&header.to_le_bytes()[..3]);
        frame.extend(*block);
    }
    frame
}

/// Returns a raw 4 MiB GPT disk with a new disk GUID, whose ESP is a FAT volume containing
/// `EFI/BOOT`. This is the disk of the release's image, which is its [`frame`].
pub(crate) fn disk() -> Vec<u8> {
    let mut disk = Cursor::new(vec![0; DISK]);
    let table = gpt::GptConfig::new().writable(true);
    let mut table = table.create_from_device(&mut disk, None).expect("a table");
    let id = table.add_partition("esp", 2 << 20, gpt::partition_types::EFI, 0, None);
    let esp = table.partitions()[&id.expect("a partition")].clone();
    table.write().expect("the table");
    let sector = gpt::disk::LogicalBlockSize::Lb512;
    let start = esp.bytes_start(sector).expect("its start") as usize;
    let end = start + esp.bytes_len(sector).expect("its length") as usize;
    let mut disk = disk.into_inner();
    let mut volume = Cursor::new(disk[start..end].to_vec());
    fatfs::format_volume(&mut volume, fatfs::FormatVolumeOptions::new()).expect("FAT");
    {
        let fat = fatfs::FileSystem::new(&mut volume, fatfs::FsOptions::new()).expect("FAT");
        fat.root_dir().create_dir("EFI").expect("a directory");
        fat.unmount().expect("unmounted");
    }
    disk[start..end].copy_from_slice(&volume.into_inner());
    disk
}

/// Returns the bytes of the credential of the FAT volume `volume`, an ESP, where a provider writes
/// it ([`infrastructure::disk::CREDENTIAL`]).
///
/// # Panics
///
/// Panics if the volume contains no credential.
pub(crate) fn credential<V: std::io::Read + std::io::Write + std::io::Seek>(volume: V) -> Vec<u8> {
    let fat = fatfs::FileSystem::new(volume, fatfs::FsOptions::new()).expect("a FAT volume");
    let mut file = fat
        .root_dir()
        .open_file(infrastructure::disk::CREDENTIAL)
        .expect("the credential's file");
    let mut held = Vec::new();
    file.read_to_end(&mut held).expect("its bytes");
    held
}

/// Returns the bytes of the ESP of `disk`, a raw GPT disk.
pub(crate) fn esp(disk: Vec<u8>) -> Vec<u8> {
    let table = gpt::GptConfig::new()
        .writable(false)
        .open_from_device(Cursor::new(disk.clone()));
    let table = table.expect("a partition table");
    let sector = *table.logical_block_size();
    let esp = table
        .partitions()
        .values()
        .find(|partition| partition.part_type_guid == gpt::partition_types::EFI);
    let esp = esp.expect("an ESP");
    let start = esp.bytes_start(sector).expect("its start") as usize;
    disk[start..start + esp.bytes_len(sector).expect("its length") as usize].to_vec()
}

/// Returns the first `size` bytes of the disk in `archive`, the gzipped tar in which a provider
/// stages a disk for Compute Engine to import. The archive pads the disk to whole GiB.
///
/// # Panics
///
/// Panics if `archive` is not a gzipped tar of one file.
#[must_use]
pub(crate) fn staged(archive: &[u8], size: usize) -> Vec<u8> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(archive));
    let mut entries = archive.entries().expect("a tar");
    let disk = entries.next().expect("the disk").expect("a tar's entry");
    let mut staged = Vec::new();
    disk.take(size as u64)
        .read_to_end(&mut staged)
        .expect("the disk's bytes");
    staged
}
