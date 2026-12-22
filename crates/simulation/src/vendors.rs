//! Stand-ins for the vendors that the providers call. [`Cloudflare`], [`Google`] and [`Github`]
//! serve their APIs from an in-memory account, and accept only requests that carry the account's
//! token (`tokens`). This module also builds the image a machine is created from, and reads a
//! machine's credential from its disk.

use std::collections::BTreeMap;
use std::io::{Cursor, Read as _};
use std::net::IpAddr;
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderValue, Method, StatusCode, header};
use schema::Name;
use serde_json::{Value, json};

pub(crate) use failing::Refusal;
pub use failing::{Failed, Failing, Failures};

mod failing;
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

/// Returns the email of the stand-in's service account, which its key asserts.
#[must_use]
pub fn service_account() -> String {
    format!("locket@{PROJECT}.iam.gserviceaccount.com")
}

/// Returns each vendor's token, as stored in its `accounts/<vendor>/token.secret`, for each
/// vendor that `locket` configures an account of. The tokens are Cloudflare's and GitHub's API
/// tokens, and the key of Google's service account in the format Google writes.
#[must_use]
pub fn tokens(locket: &manifest::Locket) -> BTreeMap<Name, String> {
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
    let tokens = tokens
        .into_iter()
        .map(|(vendor, token)| (Name::from_static(vendor), token));
    tokens
        .filter(|(vendor, _)| {
            (locket.accounts.get(vendor)).is_some_and(|accounts| !accounts.is_empty())
        })
        .collect()
}

/// Returns the bearer token of `request`, or `None` if it has none.
pub(crate) fn bearer(request: &http::Request<Bytes>) -> Option<&str> {
    let authorization = request.headers().get(header::AUTHORIZATION)?;
    authorization.to_str().ok()?.strip_prefix("Bearer ")
}

/// The address Compute Engine assigns an instance.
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

/// Returns `response` with the header `name` set to `value`.
pub(crate) fn with(
    mut response: http::Response<Bytes>,
    name: impl header::IntoHeaderName,
    value: &str,
) -> http::Response<Bytes> {
    let value = HeaderValue::from_str(value).expect("a header's value");
    response.headers_mut().insert(name, value);
    response
}

/// Returns the query parameter `name` of `request` as a number, or `None` if it has none.
fn numbered(request: &http::Request<Bytes>, name: &str) -> Option<usize> {
    let query = request.uri().query().unwrap_or_default();
    let mut pairs = url::form_urlencoded::parse(query.as_bytes());
    pairs
        .find(|(key, _)| key == name)
        .and_then(|(_, value)| value.parse().ok())
}

/// A vendor's stand-in: the account it serves over the vendor's API, the requests it records,
/// and how it fails ([`Failing`]).
pub trait Vendor {
    /// Returns the stand-in's failures.
    fn failures(&self) -> &Failures;

    /// Returns the stand-in's failures, to change how it fails.
    fn failures_mut(&mut self) -> &mut Failures;

    /// Returns each request the stand-in recorded, as its method and path.
    fn requests(&self) -> &[(Method, String)];

    /// Returns each thing the account has, as its kind and name, in order, once for each such
    /// thing.
    fn things(&self) -> Vec<String>;

    /// Fails as `failing` configures from now on.
    fn fail(&mut self, failing: Failing) {
        self.failures_mut().set(failing);
    }

    /// Returns what the stand-in's failures did.
    fn failed(&self) -> Failed {
        self.failures().failed()
    }

    /// Returns each recorded request that is not a read.
    fn writes(&self) -> Vec<(Method, String)> {
        let requests = self.requests().iter();
        let writes = requests.filter(|(method, _)| method != Method::GET);
        writes.cloned().collect()
    }
}

impl Vendor for Cloudflare {
    fn failures(&self) -> &Failures {
        &self.failures
    }

    fn failures_mut(&mut self) -> &mut Failures {
        &mut self.failures
    }

    fn requests(&self) -> &[(Method, String)] {
        &self.requests
    }

    /// Returns each record, as its type, name and content, and each setting of the zone.
    fn things(&self) -> Vec<String> {
        let records = self.records.iter().map(|record| {
            let (kind, name, content) = (&record["type"], &record["name"], &record["content"]);
            format!("record {kind} {name} {content}")
        });
        let settings = self.settings.keys().map(|id| format!("setting {id}"));
        let mut things: Vec<String> = records.chain(settings).collect();
        things.sort();
        things
    }
}

impl Vendor for Github {
    fn failures(&self) -> &Failures {
        &self.failures
    }

    fn failures_mut(&mut self) -> &mut Failures {
        &mut self.failures
    }

    fn requests(&self) -> &[(Method, String)] {
        &self.requests
    }

    /// Returns each repository, member and invitation.
    fn things(&self) -> Vec<String> {
        let named = |kind: &str, names: &mut dyn Iterator<Item = &String>| {
            names
                .map(|name| format!("{kind} {name}"))
                .collect::<Vec<_>>()
        };
        let mut things = named("repository", &mut self.repositories.keys());
        things.extend(named("member", &mut self.members.keys()));
        things.extend(named("invitation", &mut self.invitations.keys()));
        things.sort();
        things
    }
}

impl Vendor for Google {
    fn failures(&self) -> &Failures {
        &self.failures
    }

    fn failures_mut(&mut self) -> &mut Failures {
        &mut self.failures
    }

    /// Returns each request to Compute Engine's API.
    fn requests(&self) -> &[(Method, String)] {
        &self.requests
    }

    /// Returns Compute Engine's resources, the buckets, each upload in progress, the workload
    /// identity pools and their providers, and the objects but those that hosts write: those of
    /// a bucket that exists and is not a staging bucket, labelled with a host.
    fn things(&self) -> Vec<String> {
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
        let things = compute.chain(buckets).chain(objects).chain(uploads);
        let mut things: Vec<String> = things.chain(pools).chain(providers).collect();
        things.sort();
        things
    }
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
    pub(crate) failures: Failures,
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
            failures: Failures::default(),
        }
    }
}

impl Cloudflare {
    /// Adds a record to [`ZONE`] with the comment `comment`.
    pub fn add(&mut self, kind: &str, name: &str, content: &str, comment: Option<&str>) {
        self.next += 1;
        let id = format!("r{}", self.next);
        let record = json!({ "id": id, "zone_id": "z1", "type": kind, "name": name, "content": content, "ttl": 1, "comment": comment });
        self.records.push(record);
    }

    /// Responds to `request` at `now`, measured from the Unix epoch, as Cloudflare's API does. A
    /// request that its failures refuse is not read.
    pub(crate) fn answer(
        &mut self,
        request: &http::Request<Bytes>,
        now: Duration,
    ) -> http::Response<Bytes> {
        if let Some(refusal) = self.failures.refusal(now) {
            let (status, code, message) = match refusal {
                Refusal::Limited { .. } => (
                    StatusCode::TOO_MANY_REQUESTS,
                    971,
                    "Please wait and consider throttling your request speed",
                ),
                Refusal::Unavailable => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    10000,
                    "Service Unavailable",
                ),
            };
            let errors = json!([{ "code": code, "message": message }]);
            let refused = answer(
                status,
                &json!({ "success": false, "errors": errors, "result": null }),
            );
            return match refusal {
                Refusal::Limited { after, .. } => with(
                    refused,
                    header::RETRY_AFTER,
                    &Refusal::seconds(after).to_string(),
                ),
                Refusal::Unavailable => refused,
            };
        }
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
        let number = numbered(request, "page").unwrap_or(1).max(1);
        let failures = &self.failures;
        let list = |result: Vec<Value>| {
            let size = failures.size();
            let pages = match size {
                usize::MAX => 1,
                size => result.len().div_ceil(size).max(1),
            };
            let (result, _) = failures.page(result, (number - 1).saturating_mul(size));
            let info = json!({ "page": number, "total_pages": pages });
            let body =
                json!({ "success": true, "errors": [], "result": result, "result_info": info });
            answer(StatusCode::OK, &body)
        };
        let segments: Vec<&str> = path.split('/').collect();
        let exists = |zone: &str| self.zones.iter().any(|(id, _)| id == zone);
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
                if let (Some(existing), Value::Object(fields)) =
                    (self.bot_management.as_object_mut(), body(request))
                {
                    existing.extend(fields);
                }
                ok(self.bot_management.clone())
            }
            (Method::GET, ["zones", zone, "dns_records"]) if exists(zone) => list(
                self.records
                    .iter()
                    .filter(|record| record["zone_id"] == *zone)
                    .cloned()
                    .collect(),
            ),
            (Method::POST, ["zones", zone, "dns_records"]) if exists(zone) => {
                let written = body(request);
                let identical = self.records.iter().any(|record| {
                    let same = |field: &str| record[field] == written[field];
                    record["zone_id"] == *zone && same("type") && same("name") && same("content")
                });
                if identical {
                    let errors = json!([{ "code": 81058, "message": "An identical record already exists." }]);
                    let refused = json!({ "success": false, "errors": errors, "result": null });
                    return answer(StatusCode::BAD_REQUEST, &refused);
                }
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

    /// Returns the addresses `name` resolves to in the account: the contents of its `A` and `AAAA`
    /// records in a zone of the account that contains it.
    pub(crate) fn resolve(&self, name: &str) -> Vec<IpAddr> {
        let zoned = |record: &Value| {
            self.zones.iter().any(|(id, zone)| {
                let within = name == zone || name.ends_with(&format!(".{zone}"));
                record["zone_id"] == *id && within
            })
        };
        let addressed = self.records.iter().filter(|record| {
            record["name"] == name
                && ["A", "AAAA"].contains(&record["type"].as_str().unwrap_or_default())
        });
        let addressed = addressed.filter(|record| zoned(record));
        let addresses = addressed.filter_map(|record| record["content"].as_str()?.parse().ok());
        addresses.collect()
    }

    /// Returns what the account contains, which only a write changes: its zones, their records,
    /// and the zone's settings and bot management.
    #[must_use]
    pub fn contents(&self) -> Value {
        json!({
            "zones": self.zones,
            "records": self.records,
            "settings": self.settings,
            "bot_management": self.bot_management,
        })
    }
}

/// A Google Cloud project.
///
/// It contains Compute Engine's resources by collection and name; the buckets, each bucket's IAM
/// policy, and the objects by bucket and name; the uploads in progress; the workload identity
/// pools and their providers; and each access token issued. It also records each request to
/// Compute Engine's API by its path below the project.
#[derive(Debug, Default)]
pub struct Google {
    /// Compute Engine's resources: each collection, such as `instances` or `resourcePolicies`,
    /// with its resources by name.
    pub compute: BTreeMap<String, BTreeMap<String, Value>>,
    /// Each request to Compute Engine's API, as its method and path.
    pub requests: Vec<(Method, String)>,
    /// The number of times Resource Manager was asked for the project's number.
    pub numbered: usize,
    /// Each bucket, by name.
    pub buckets: BTreeMap<String, Value>,
    /// Each bucket's IAM policy, if one is set, by the bucket's name.
    pub iam: BTreeMap<String, Value>,
    /// Each object, by its bucket and name.
    pub objects: BTreeMap<(String, String), Vec<u8>>,
    /// Each upload in progress, as its bucket, its name and the bytes received so far.
    pub uploads: BTreeMap<String, (String, String, Vec<u8>)>,
    /// The parts of each multipart XML API upload in progress, by upload id and part number.
    pub(crate) parts: BTreeMap<String, BTreeMap<u32, Vec<u8>>>,
    /// Each workload identity pool, by its id. A deleted pool stays, with the state `DELETED`, as
    /// Google keeps it for 30 days.
    pub pools: BTreeMap<String, Value>,
    /// Each provider of a pool, by the pool's id and the provider's id. A deleted provider stays,
    /// with the state `DELETED`, as Google keeps it for 30 days.
    pub providers: BTreeMap<(String, String), Value>,
    /// Each access token issued by the OAuth 2.0 token endpoint or the Security Token Service,
    /// with the principal it was issued to.
    pub(crate) tokens: BTreeMap<String, String>,
    /// Each Compute Engine operation, by its name: its link, and the polls for which it is still
    /// `RUNNING`.
    pub(crate) operations: BTreeMap<String, (String, u32)>,
    pub(crate) failures: Failures,
}

/// The link of the project in Compute Engine's API.
fn project() -> String {
    format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}")
}

/// The fields by which a resource of one collection uses a resource of another: the collection,
/// the JSON pointer of the link, and the collection linked to. Compute Engine refuses a resource
/// that uses one that does not exist, and the deletion of a resource another uses.
const USES: [(&str, &str, &str); 2] = [
    ("instances", "/networkInterfaces/0/network", "networks"),
    ("firewalls", "/network", "networks"),
];

/// Returns the name of the resource that `resource` links to at `pointer`, if it links to one.
fn used<'a>(resource: &'a Value, pointer: &str) -> Option<&'a str> {
    resource.pointer(pointer)?.as_str().map(last)
}

/// Applies the JSON merge patch `patch` to `value` (RFC 7396), as a `PATCH` to Compute Engine's
/// API does.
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

/// Returns Compute Engine's operation at `link`, `RUNNING` if `running` is set and `DONE`
/// otherwise.
fn operation(link: &str, running: bool) -> http::Response<Bytes> {
    let status = if running { "RUNNING" } else { "DONE" };
    let operation = json!({ "kind": "compute#operation", "name": last(link), "status": status, "selfLink": link });
    answer(StatusCode::OK, &operation)
}

/// Returns the page of `items` that the page token of `request` begins, with the token of the
/// next page if another follows, as Google's APIs page a list.
fn paged<T>(
    failures: &Failures,
    request: &http::Request<Bytes>,
    items: Vec<T>,
) -> (Vec<T>, Option<String>) {
    let from = numbered(request, "pageToken").unwrap_or(0);
    let (page, next) = failures.page(items, from);
    (page, next.map(|next| next.to_string()))
}

/// Returns the last segment of `link`.
fn last(link: &str) -> &str {
    link.rsplit('/').next().unwrap_or(link)
}

/// Returns Compute Engine's response for an invalid request, with `message`.
pub(crate) fn invalid(message: &str) -> http::Response<Bytes> {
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
    /// Returns Compute Engine's response for an operation started in `scope`, which is
    /// `RUNNING` for the polls its failures configure, then `DONE`.
    fn started(&mut self, scope: &str) -> http::Response<Bytes> {
        let name = format!("operation-{}", self.operations.len() + 1);
        let link = format!("{}/{scope}/operations/{name}", project());
        let polls = self.failures.polls();
        self.operations.insert(name, (link.clone(), polls));
        operation(&link, polls > 0)
    }

    /// Responds to a poll of the operation `name`: `RUNNING` while it has polls left, then
    /// `DONE`.
    fn poll(&mut self, name: &str) -> http::Response<Bytes> {
        let Some((link, polls)) = self.operations.get_mut(name) else {
            return absent(name);
        };
        let running = *polls > 0;
        if running {
            *polls -= 1;
            self.failures.polled();
        }
        operation(link, running)
    }

    /// Returns what the project contains, which only a write changes: Compute Engine's
    /// resources; the buckets, their IAM policies, their objects, each named by its bucket and
    /// name with the SHA-256 of its bytes, and the uploads and parts in progress; and the
    /// workload identity pools and their providers.
    #[must_use]
    pub fn contents(&self) -> Value {
        let hex = |bytes: &[u8]| -> String {
            let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, bytes);
            digest
                .as_ref()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        };
        let objects: BTreeMap<String, String> = (self.objects.iter())
            .map(|((bucket, name), bytes)| (format!("{bucket}/{name}"), hex(bytes)))
            .collect();
        let uploads: BTreeMap<&String, String> = (self.uploads.iter())
            .map(|(id, (bucket, name, bytes))| (id, format!("{bucket}/{name} {}", hex(bytes))))
            .collect();
        let parts = self.parts.iter().map(|(id, parts)| {
            let parts = parts
                .iter()
                .map(|(part, bytes)| (part.to_string(), hex(bytes)));
            (id, parts.collect::<BTreeMap<String, String>>())
        });
        let parts: BTreeMap<&String, BTreeMap<String, String>> = parts.collect();
        let providers: BTreeMap<String, &Value> = (self.providers.iter())
            .map(|((pool, provider), value)| (format!("{pool}/{provider}"), value))
            .collect();
        json!({
            "compute": self.compute,
            "buckets": self.buckets,
            "iam": self.iam,
            "objects": objects,
            "uploads": uploads,
            "parts": parts,
            "pools": self.pools,
            "providers": providers,
        })
    }

    /// Returns the resource `name` of the collection `collection`, if it exists.
    #[must_use]
    pub fn resource(&self, collection: &str, name: &str) -> Option<&Value> {
        self.compute.get(collection)?.get(name)
    }

    /// Returns the resources of the collection `collection`.
    fn resources(&self, collection: &str) -> impl Iterator<Item = &Value> {
        self.compute
            .get(collection)
            .into_iter()
            .flat_map(BTreeMap::values)
    }

    /// Returns the raw disk that the boot disk of `instance` is created from: the disk in the
    /// archive from which its image was imported. Returns `None` if the instance, its image or
    /// the archive does not exist.
    pub(crate) fn boot(&self, instance: &str) -> Option<Vec<u8>> {
        let disks = self.resource("instances", instance)?["disks"].as_array()?;
        let boot = disks.iter().find(|disk| disk["boot"] == json!(true))?;
        let image = last(boot["initializeParams"]["sourceImage"].as_str()?);
        let source = self.resource("images", image)?["rawDisk"]["source"].as_str()?;
        let source = source.strip_prefix("https://storage.googleapis.com/")?;
        let (bucket, object) = source.split_once('/')?;
        let archive = self.objects.get(&(bucket.to_owned(), object.to_owned()))?;
        Some(staged(archive, DISK))
    }

    /// Returns the public address of the instance `instance`, or `None` if it has none.
    #[must_use]
    pub fn address(&self, instance: &str) -> Option<IpAddr> {
        let instance = self.resource("instances", instance)?;
        let address = &instance["networkInterfaces"][0]["accessConfigs"][0]["natIP"];
        address.as_str()?.parse().ok()
    }

    /// Responds to `request` as Google's APIs do at `now`, measured from the Unix epoch. A
    /// request that its failures refuse is not read.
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
        if let Some(refusal) = self.failures.refusal(now) {
            return google::declined(request, refusal);
        }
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
                self.compute(request, &path)
            }
            "cloudresourcemanager.googleapis.com" if path == format!("/v3/projects/{PROJECT}") => {
                self.numbered += 1;
                answer(
                    StatusCode::OK,
                    &json!({ "name": format!("projects/{NUMBER}"), "projectId": PROJECT }),
                )
            }
            "cloudresourcemanager.googleapis.com" => absent(path),
            "iam.googleapis.com" => self.iam(request),
            "sts.googleapis.com" => self.exchange(request, now),
            _ => self.storage(request),
        }
    }

    /// Responds to `request`, to Compute Engine's API for `path`, relative to the project: a
    /// list of a collection, of its resources in one scope or aggregated by scope; an insert, a
    /// get, a patch or a delete of a resource; or a poll of an operation, which is not recorded.
    /// Any other request, such as an action on a disk or an instance, is not modelled, and is
    /// answered that its resource does not exist.
    fn compute(&mut self, request: &http::Request<Bytes>, path: &str) -> http::Response<Bytes> {
        let (method, body) = (request.method(), body(request));
        let segments: Vec<&str> = path.split('/').collect();
        match (method.clone(), segments.as_slice()) {
            (Method::GET, [.., "operations", name])
            | (Method::POST, [.., "operations", name, "wait"]) => return self.poll(name),
            _ => {}
        }
        self.requests.push((method.clone(), path.to_owned()));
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
            _ => absent(path),
        }
    }

    /// Returns the page of the aggregated list of `collection` that `request` asks for: its
    /// resources grouped by scope, a zone or a region.
    fn aggregated(
        &self,
        request: &http::Request<Bytes>,
        collection: &str,
    ) -> http::Response<Bytes> {
        let project = format!("{}/", project());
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
    /// `regions/<region>`), linked to its scope and to itself. An instance creates each disk its
    /// `initializeParams` describe and is given the address [`ADDRESS`] unless it names one that
    /// no other instance has; an address is given the lowest address from 203.0.113.7 that no
    /// address has.
    fn insert(
        &mut self,
        scope: &str,
        collection: &str,
        mut resource: Value,
    ) -> http::Response<Bytes> {
        let name = resource["name"].as_str().unwrap_or_default().to_owned();
        if self.resource(collection, &name).is_some() {
            return google::conflict(&name);
        }
        let uses = USES.iter().filter(|(user, _, _)| *user == collection);
        for (_, pointer, collection) in uses {
            let name = used(&resource, pointer);
            if let Some(name) = name.filter(|name| self.resource(collection, name).is_none()) {
                return absent(&format!("{collection} {name}"));
            }
        }
        let link = format!("{}/{scope}", project());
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
    /// type as a link, its internal address, its public address, and a disk for each attached
    /// disk its `initializeParams` describe.
    ///
    /// # Errors
    ///
    /// Returns Compute Engine's response if another instance has its public address.
    fn attach(&mut self, scope: &str, instance: &mut Value) -> Result<(), http::Response<Bytes>> {
        let machine_type = instance["machineType"].as_str().unwrap_or_default();
        instance["machineType"] = json!(format!("{}/{machine_type}", project()));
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
        let attached = instance["disks"].as_array_mut().into_iter().flatten();
        for disk in attached.filter(|disk| disk["initializeParams"].is_object()) {
            let created = &disk["initializeParams"];
            let size = created["diskSizeGb"].as_str().unwrap_or("10").to_owned();
            let name = created["diskName"].as_str().unwrap_or_default().to_owned();
            disk["diskSizeGb"] = json!(size);
            disk["source"] = json!(format!("{}/{scope}/disks/{name}", project()));
            let disk = json!({ "name": name, "sizeGb": size });
            let created = self.insert(scope, "disks", disk);
            if !created.status().is_success() {
                return Err(created);
            }
        }
        Ok(())
    }

    /// Deletes the resource `name` of `collection` in `scope`, unless another resource uses it.
    /// An instance's disks that are deleted with it are deleted too.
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
                let (items, next) = paged(&self.failures, request, items);
                answer(
                    StatusCode::OK,
                    &json!({ "kind": "storage#buckets", "items": items, "nextPageToken": next }),
                )
            }
            (Method::POST, ["storage", "v1", "b"]) => {
                let mut bucket = body(request);
                let name = bucket["name"].as_str().unwrap_or_default().to_owned();
                if self.buckets.contains_key(&name) {
                    return google::conflict(&name);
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
    pub(crate) failures: Failures,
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
            failures: Failures::default(),
        }
    }
}

/// Returns GitHub's response for a missing resource.
fn missing() -> http::Response<Bytes> {
    answer(StatusCode::NOT_FOUND, &json!({ "message": "Not Found" }))
}

impl Github {
    /// Adds the repository `name`, archived if `archived` is true.
    pub fn add(&mut self, name: &str, archived: bool) {
        let repository = json!({
            "id": self.repositories.len() + 1, "name": name, "private": false,
            "visibility": "public", "description": null, "has_issues": true,
            "has_projects": true, "has_wiki": true, "archived": archived,
        });
        self.repositories.insert(name.to_owned(), repository);
    }

    /// Returns the page of `items` that `request` asks for, with a `Link` header that names the
    /// next page if another follows.
    fn listed(&self, request: &http::Request<Bytes>, items: Vec<Value>) -> http::Response<Bytes> {
        let size = self.failures.size();
        let number = numbered(request, "page").unwrap_or(1).max(1);
        let (items, next) = self.failures.page(items, (number - 1).saturating_mul(size));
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

    /// Responds to `request` at `now`, measured from the Unix epoch, as GitHub's REST API does. A
    /// request that its failures refuse is not read; a rate limit is GitHub's secondary limit,
    /// `403 Forbidden` or `429 Too Many Requests` with `Retry-After`.
    pub(crate) fn answer(
        &mut self,
        request: &http::Request<Bytes>,
        now: Duration,
    ) -> http::Response<Bytes> {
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
                if let (Some(existing), Value::Object(fields)) =
                    (self.organization.as_object_mut(), body(request))
                {
                    existing.extend(fields);
                }
                ok(&self.organization)
            }
            (Method::GET, ["orgs", OWNER, "members"]) => {
                let role = query.get("role").cloned().unwrap_or_default();
                let members: Vec<Value> = (self.members.iter())
                    .filter(|(_, current)| **current == role)
                    .map(|(login, _)| json!({ "login": login, "type": "User" }))
                    .collect();
                self.listed(request, members)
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
                    Some(current) => {
                        current.clone_from(&role);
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
                let removed = self
                    .members
                    .remove(*user)
                    .or(self.invitations.remove(*user));
                match removed {
                    Some(_) => empty(StatusCode::NO_CONTENT),
                    None => missing(),
                }
            }
            (Method::GET, ["orgs", OWNER, "repos"]) => {
                self.listed(request, self.repositories.values().cloned().collect())
            }
            (Method::POST, ["orgs", OWNER, "repos"]) => {
                let name = body(request)["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                if self.repositories.contains_key(&name) {
                    let errors = json!([{ "resource": "Repository", "code": "custom", "field": "name",
                        "message": "name already exists on this account" }]);
                    let refused =
                        json!({ "message": "Repository creation failed.", "errors": errors });
                    return answer(StatusCode::UNPROCESSABLE_ENTITY, &refused);
                }
                self.add(&name, false);
                let repository = self
                    .repositories
                    .get_mut(&name)
                    .expect("the repository just added");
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
                if let Some(existing) = repository.as_object_mut() {
                    existing.extend(fields);
                }
                ok(repository)
            }
            _ => missing(),
        }
    }

    /// Returns what the account contains, which only a write changes: the organization's
    /// settings, its members, its invitations and its repositories.
    #[must_use]
    pub fn contents(&self) -> Value {
        json!({
            "organization": self.organization,
            "members": self.members,
            "invitations": self.invitations,
            "repositories": self.repositories,
        })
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

/// Returns the bytes of the credential of the FAT volume `volume`, an ESP, where a host reads it:
/// [`identity::Credential::PATH`], below `/boot`, at which the ESP is mounted.
///
/// # Panics
///
/// Panics if the volume contains no credential.
pub(crate) fn credential<V: std::io::Read + std::io::Write + std::io::Seek>(volume: V) -> Vec<u8> {
    let fat = fatfs::FileSystem::new(volume, fatfs::FsOptions::new()).expect("a FAT volume");
    let path = identity::Credential::<identity::Host>::PATH.strip_prefix("/boot/");
    let mut file = fat
        .root_dir()
        .open_file(path.expect("the ESP is mounted at `/boot`"))
        .expect("the credential's file");
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).expect("its bytes");
    bytes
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
