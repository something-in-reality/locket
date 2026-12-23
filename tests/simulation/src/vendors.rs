//! Stand-ins for the vendors that the providers call. [`Cloudflare`], [`Google`] and [`Github`]
//! serve their APIs from an in-memory account, and accept only requests that carry the account's
//! token (`tokens`). This module also builds the image a machine is created from, and reads a
//! machine's credential from its disk.

use std::collections::BTreeMap;
use std::io::{Cursor, Read as _};
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderValue, Method, StatusCode, header};
use schema::Name;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(crate) use failing::Refusal;
pub use failing::{Failed, Failing, Failures};

mod failing;
mod google;

/// The name of the zone in the Cloudflare account.
pub const ZONE: &str = "example.org";

/// The id of the Google Cloud project.
pub const PROJECT: &str = "acme";

/// The Cloudflare account's API token.
const CLOUDFLARE_TOKEN: &str = "cloudflare-token";

/// The GitHub account's token.
const GITHUB_TOKEN: &str = "github-token";

/// The endpoint at which Google exchanges a service account's assertion for an access token.
const TOKEN_URI: &str = "https://oauth2.googleapis.com/token";

/// A service account of Google Cloud, in the format in which Google writes its key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceAccount {
    /// The kind of credential: `service_account`.
    pub r#type: String,
    /// The account's email, which its key asserts.
    pub client_email: String,
    /// The account's private key, as PKCS #8 in PEM.
    pub private_key: String,
    /// The endpoint that exchanges an assertion for an access token.
    pub token_uri: String,
}

impl Default for ServiceAccount {
    /// Returns the service account of the stand-in's project, [`PROJECT`].
    fn default() -> ServiceAccount {
        ServiceAccount {
            r#type: "service_account".to_owned(),
            client_email: format!("locket@{PROJECT}.iam.gserviceaccount.com"),
            private_key: SERVICE_ACCOUNT_KEY.to_owned(),
            token_uri: TOKEN_URI.to_owned(),
        }
    }
}

/// Returns each stand-in's token, as stored in its `accounts/<vendor>/token.secret`, for each
/// vendor that `locket` configures an account of. The tokens are Cloudflare's and GitHub's API
/// tokens, and the key of Google's service account in the format Google writes.
#[must_use]
pub fn tokens(locket: &manifest::Locket) -> BTreeMap<Name, String> {
    let google = json!(ServiceAccount::default());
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

    /// Returns each record, as its type, name and content, and each setting of each zone.
    fn things(&self) -> Vec<String> {
        let records = self.records.iter().map(|record| {
            let (kind, name, content) = (&record["type"], &record["name"], &record["content"]);
            format!("record {kind} {name} {content}")
        });
        let settings = (self.zones.values())
            .flat_map(|zone| zone.settings.keys().map(|id| format!("setting {id}")));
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
        let mut things = Vec::new();
        for owner in self.owners.values() {
            things.extend(named("repository", &mut owner.repositories.keys()));
            things.extend(named("member", &mut owner.members.keys()));
            things.extend(named("invitation", &mut owner.invitations.keys()));
        }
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
/// It contains its zones, with [`ZONE`] as `z1`; their records, each with its zone's id; and each
/// request received, with the body of each write.
#[derive(Debug)]
pub struct Cloudflare {
    /// The API token the account accepts.
    pub token: String,
    /// Each zone, by its id.
    pub zones: BTreeMap<String, Zone>,
    /// Each record, in the form the API returns.
    pub records: Vec<Value>,
    /// The number of the next record created.
    pub next: u64,
    /// Each request received, as its method and path.
    pub requests: Vec<(Method, String)>,
    /// The body of each write, in order.
    pub bodies: Vec<Value>,
    pub(crate) failures: Failures,
}

/// A zone of a [`Cloudflare`] account.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Zone {
    /// Its name.
    pub name: String,
    /// Its settings, by id.
    pub settings: BTreeMap<String, Value>,
    /// Its bot management.
    pub bot_management: Value,
}

impl Zone {
    /// Creates the zone `name`, with no settings.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Zone {
        Zone {
            name: name.into(),
            settings: BTreeMap::new(),
            bot_management: json!({}),
        }
    }
}

impl Default for Cloudflare {
    fn default() -> Cloudflare {
        Cloudflare {
            token: CLOUDFLARE_TOKEN.to_owned(),
            zones: BTreeMap::from([("z1".to_owned(), Zone::new(ZONE))]),
            records: Vec::new(),
            next: 0,
            requests: Vec::new(),
            bodies: Vec::new(),
            failures: Failures::default(),
        }
    }
}

/// Returns the record types of an address or an alias, of which a name may have either but not
/// both, and none where it has an `NS` record.
const RESOLVED: [&str; 3] = ["A", "AAAA", "CNAME"];

/// Returns the code and message with which Cloudflare refuses `written`, a record of a zone,
/// beside the zone's other records `others`, or `None` if it accepts it:
///
/// - a record of the same type, name and content or data exists;
/// - a name with a `CNAME` record takes no `A`, `AAAA` or other `CNAME` record, and a name with
///   one of these takes no `CNAME` ([Records with same name]);
/// - a name with an `NS` record takes no `A`, `AAAA` or `CNAME` record ([Existing NS record]).
///
/// [Records with same name]: https://developers.cloudflare.com/dns/manage-dns-records/troubleshooting/records-with-same-name/
/// [Existing NS record]: https://developers.cloudflare.com/dns/manage-dns-records/troubleshooting/existing-ns-record/
fn clash<'a>(
    others: impl Iterator<Item = &'a Value>,
    written: &Value,
) -> Option<(u32, &'static str)> {
    fn text<'a>(record: &'a Value, field: &str) -> &'a str {
        record[field].as_str().unwrap_or_default()
    }
    let kind = text(written, "type");
    let resolved = RESOLVED.contains(&kind);
    others
        .filter(|other| text(other, "name").eq_ignore_ascii_case(text(written, "name")))
        .find_map(|other| {
            let beside = text(other, "type");
            let alias = [beside, kind].contains(&"CNAME");
            let same = |field: &str| other[field] == written[field];
            if beside == kind && same("content") && same("data") {
                Some((81058, "An identical record already exists."))
            } else if resolved && RESOLVED.contains(&beside) && alias {
                let message = "An A, AAAA, or CNAME record with that host already exists.";
                Some((81053, message))
            } else if resolved && beside == "NS" {
                Some((81056, "NS records with that host already exist."))
            } else {
                None
            }
        })
}

impl Cloudflare {
    /// Returns the zone `name`, if the account has it.
    #[must_use]
    pub fn zone(&mut self, name: &str) -> Option<&mut Zone> {
        self.zones.values_mut().find(|zone| zone.name == name)
    }

    /// Returns Cloudflare's refusal of `written`, a record of the zone with the id `zone`, beside
    /// the zone's other records: those but the one with the id `own`.
    fn refused(
        &self,
        zone: &str,
        own: Option<&str>,
        written: &Value,
    ) -> Option<http::Response<Bytes>> {
        let others = self.records.iter();
        let others =
            others.filter(|record| record["zone_id"] == *zone && record["id"].as_str() != own);
        let (code, message) = clash(others, written)?;
        let errors = json!([{ "code": code, "message": message }]);
        let refused = json!({ "success": false, "errors": errors, "result": null });
        Some(answer(StatusCode::BAD_REQUEST, &refused))
    }

    /// Returns an id that no record has.
    fn unused(&mut self) -> String {
        loop {
            self.next += 1;
            let id = format!("r{}", self.next);
            if self.records.iter().all(|record| record["id"] != *id) {
                return id;
            }
        }
    }

    /// Adds a record to [`ZONE`] with the comment `comment`.
    pub fn add(&mut self, kind: &str, name: &str, content: &str, comment: Option<&str>) {
        let id = self.unused();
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
        if bearer(request) != Some(self.token.as_str()) {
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
        let unrouted = || {
            answer(
                StatusCode::NOT_FOUND,
                &json!({ "errors": [{ "code": 7003, "message": "No route for that URI" }] }),
            )
        };
        if let ["zones", zone, ..] = segments.as_slice()
            && !self.zones.contains_key(*zone)
        {
            return unrouted();
        }
        match (request.method().clone(), segments.as_slice()) {
            (Method::GET, ["zones"]) => list(
                self.zones
                    .iter()
                    .filter(|(_, zone)| named.as_ref().is_none_or(|named| *named == zone.name))
                    .map(|(id, zone)| json!({ "id": id, "name": zone.name }))
                    .collect(),
            ),
            (Method::GET, ["zones", zone, "settings"]) => list(
                self.zones[*zone]
                    .settings
                    .iter()
                    .map(|(id, value)| json!({ "id": id, "value": value, "editable": true }))
                    .collect(),
            ),
            (Method::GET, ["zones", zone, "settings", id]) => {
                match self.zones[*zone].settings.get(*id) {
                    Some(value) => ok(json!({ "id": id, "value": value })),
                    None => answer(
                        StatusCode::NOT_FOUND,
                        &json!({ "errors": [{ "code": 1003, "message": "Invalid or missing zone setting" }] }),
                    ),
                }
            }
            (Method::PATCH, ["zones", zone, "settings", id]) => {
                let value = body(request)["value"].clone();
                if let Some(zone) = self.zones.get_mut(*zone) {
                    zone.settings.insert((*id).to_owned(), value.clone());
                }
                ok(json!({ "id": id, "value": value }))
            }
            (Method::GET, ["zones", zone, "bot_management"]) => {
                ok(self.zones[*zone].bot_management.clone())
            }
            (Method::PUT, ["zones", zone, "bot_management"]) => {
                let zone = self.zones.get_mut(*zone);
                let existing = zone.and_then(|zone| zone.bot_management.as_object_mut());
                if let (Some(existing), Value::Object(fields)) = (existing, body(request)) {
                    existing.extend(fields);
                }
                ok(self.zones[segments[1]].bot_management.clone())
            }
            (Method::GET, ["zones", zone, "dns_records"]) => list(
                self.records
                    .iter()
                    .filter(|record| record["zone_id"] == *zone)
                    .cloned()
                    .collect(),
            ),
            (Method::POST, ["zones", zone, "dns_records"]) => {
                let written = body(request);
                if let Some(refused) = self.refused(zone, None, &written) {
                    return refused;
                }
                let mut record = written.clone();
                record["id"] = json!(self.unused());
                record["zone_id"] = json!(zone);
                self.records.push(record.clone());
                ok(record)
            }
            (Method::PATCH, ["zones", zone, "dns_records", id]) => {
                let written = body(request);
                if let Some(refused) = self.refused(zone, Some(id), &written) {
                    return refused;
                }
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
            _ => unrouted(),
        }
    }

    /// Returns the addresses `name` resolves to in the account: the contents of its `A` and `AAAA`
    /// records in a zone of the account that contains it.
    pub(crate) fn resolve(&self, name: &str) -> Vec<IpAddr> {
        let zoned = |record: &Value| {
            self.zones.iter().any(|(id, zone)| {
                let within = name == zone.name || name.ends_with(&format!(".{}", zone.name));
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

    /// Returns what the account contains, which only a write changes: its zones, with their
    /// settings and bot management, and their records.
    #[must_use]
    pub fn contents(&self) -> Value {
        json!({ "zones": self.zones, "records": self.records })
    }
}

/// A Google Cloud project.
///
/// It contains Compute Engine's resources by collection and name; the buckets, each bucket's IAM
/// policy, and the objects by bucket and name; the uploads in progress; the workload identity
/// pools and their providers; and each access token issued. It also records each request to
/// Compute Engine's API by its path below the project.
#[derive(Debug)]
pub struct Google {
    /// The project's id.
    pub project: String,
    /// The project's number, which IAM uses to name it.
    pub number: String,
    /// The service account whose access tokens the project accepts.
    pub account: ServiceAccount,
    /// Compute Engine's resources: each collection, such as `instances` or `resourcePolicies`,
    /// with its resources by name.
    pub compute: BTreeMap<String, BTreeMap<String, Value>>,
    /// Each request to Compute Engine's API, as its method and path.
    pub requests: Vec<(Method, String)>,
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

impl Default for Google {
    /// Returns the project [`PROJECT`], which is empty.
    fn default() -> Google {
        Google {
            project: PROJECT.to_owned(),
            number: "123456789".to_owned(),
            account: ServiceAccount::default(),
            compute: BTreeMap::new(),
            requests: Vec::new(),
            buckets: BTreeMap::new(),
            iam: BTreeMap::new(),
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

/// Performs `action` on `resource`, of the collection `collection` in the project at `link`, with
/// the request's `body`, or returns Compute Engine's reason for refusing it. Returns `None` for an
/// action that is not modelled. An instance is stopped, started, and given another machine type
/// while it is stopped; a disk is never made smaller, and its resource policies are added and
/// removed.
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
    /// Returns the link of the project in Compute Engine's API.
    fn link(&self) -> String {
        let project = &self.project;
        format!("https://www.googleapis.com/compute/v1/projects/{project}")
    }

    /// Returns the principal of an access token of the service account.
    fn principal(&self) -> String {
        format!("serviceAccount:{}", self.account.client_email)
    }

    /// Returns Compute Engine's response for an operation started in `scope`, which is
    /// `RUNNING` for the polls its failures configure, then `DONE`.
    fn started(&mut self, scope: &str) -> http::Response<Bytes> {
        let name = format!("operation-{}", self.operations.len() + 1);
        let link = format!("{}/{scope}/operations/{name}", self.link());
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

    /// Returns whether a TCP connection from the internet reaches `address`: if it is an instance's, a
    /// firewall rule of the instance's network admits the port.
    pub(crate) fn reaches(&self, address: SocketAddr) -> bool {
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

    /// Responds to `request`, to Compute Engine's API for `path`, relative to the project: a
    /// list of a collection, of its resources in one scope or aggregated by scope; an insert, a
    /// get, a patch or a delete of a resource; an action on an instance or a disk ([`act`]); or a
    /// poll of an operation, which is not recorded. Any other request is not modelled, and is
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

    /// Returns the page of the aggregated list of `collection` that `request` asks for: its
    /// resources grouped by scope, a zone or a region.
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
    /// type as a link, its internal address, its public address, and a disk for each attached
    /// disk its `initializeParams` describe.
    ///
    /// # Errors
    ///
    /// Returns Compute Engine's response if another instance has its public address.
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

/// The login of the organization in the GitHub account.
pub const OWNER: &str = "example";

/// GitHub, as the token of one user reaches it: each owner by login, with [`OWNER`], an
/// organization, among them. It also records each request received.
#[derive(Debug)]
pub struct Github {
    /// The token GitHub accepts.
    pub token: String,
    /// The login of the token's user.
    pub user: String,
    /// Each owner, by login.
    pub owners: BTreeMap<String, Owner>,
    /// Each request received, as its method and path.
    pub requests: Vec<(Method, String)>,
    pub(crate) failures: Failures,
}

/// An owner of repositories on [`Github`].
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Owner {
    /// The organization's settings, or `None` for a user.
    pub organization: Option<Value>,
    /// Each member's role, by login.
    pub members: BTreeMap<String, String>,
    /// Each invitation's role, by login.
    pub invitations: BTreeMap<String, String>,
    /// Each repository, by name.
    pub repositories: BTreeMap<String, Value>,
}

impl Owner {
    /// Adds the repository `name`, archived if `archived` is true.
    pub fn add(&mut self, name: &str, archived: bool) {
        let repository = json!({
            "id": self.repositories.len() + 1, "name": name, "private": false,
            "visibility": "public", "description": null, "has_issues": true,
            "has_projects": true, "has_wiki": true, "archived": archived,
        });
        self.repositories.insert(name.to_owned(), repository);
    }
}

impl Default for Github {
    fn default() -> Github {
        let organization = json!({
            "login": OWNER, "id": 1, "name": "Example", "blog": "", "description": null,
            "has_organization_projects": true, "has_repository_projects": true,
            "members_can_create_repositories": true, "plan": { "name": "free" },
        });
        let owner = Owner {
            organization: Some(organization),
            ..Owner::default()
        };
        Github {
            token: GITHUB_TOKEN.to_owned(),
            user: "alice".to_owned(),
            owners: BTreeMap::from([(OWNER.to_owned(), owner)]),
            requests: Vec::new(),
            failures: Failures::default(),
        }
    }
}

/// Returns GitHub's response for a missing resource.
fn missing() -> http::Response<Bytes> {
    answer(StatusCode::NOT_FOUND, &json!({ "message": "Not Found" }))
}

/// Returns the page of `items` that `request` asks for, as `failures` page a listing, with a `Link`
/// header that names the next page if another follows.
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

impl Github {
    /// Returns the organization [`OWNER`].
    pub fn owner(&mut self) -> &mut Owner {
        self.owners.entry(OWNER.to_owned()).or_default()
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
            (Method::GET, ["repos", name]) => match owner.repositories.get(*name) {
                Some(repository) => ok(repository),
                None => missing(),
            },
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

    /// Returns what the owners contain, which only a write changes: each one's settings, members,
    /// invitations and repositories.
    #[must_use]
    pub fn contents(&self) -> Value {
        json!(self.owners)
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

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use http::{Method, StatusCode, header};
    use serde_json::{Value, json};
    use std::time::Duration;

    use super::{Cloudflare, Github, Google, Owner, Zone};

    /// Returns the `method` request to `uri` with `body`, which carries `token`.
    fn request(method: Method, uri: &str, token: &str, body: &Value) -> http::Request<Bytes> {
        http::Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Bytes::from(body.to_string()))
            .expect("a request")
    }

    /// Returns the status of the response of `cloudflare` to `record` written with `method` to
    /// `path` below `/client/v4`, with the code of its error if it is one.
    fn written(
        cloudflare: &mut Cloudflare,
        (method, path): (Method, &str),
        record: &Value,
    ) -> (StatusCode, Option<u64>) {
        let uri = format!("https://api.cloudflare.com/client/v4/{path}");
        let request = request(method, &uri, &cloudflare.token, record);
        let response = cloudflare.answer(&request, Duration::ZERO);
        let body: Value = serde_json::from_slice(response.body()).expect("JSON");
        (response.status(), body["errors"][0]["code"].as_u64())
    }

    /// Returns a record of the type `kind` at `name`.
    fn record(kind: &str, name: &str, content: &str) -> Value {
        json!({ "type": kind, "name": name, "content": content })
    }

    const ACCEPTED: (StatusCode, Option<u64>) = (StatusCode::OK, None);

    #[test]
    fn a_name_has_a_cname_or_addresses_but_not_both() {
        let refused = (StatusCode::BAD_REQUEST, Some(81053));
        let records = (Method::POST, "zones/z1/dns_records");
        let table = [
            ("CNAME", "A", refused),
            ("CNAME", "AAAA", refused),
            ("CNAME", "CNAME", refused),
            ("CNAME", "TXT", ACCEPTED),
            ("A", "CNAME", refused),
            ("AAAA", "CNAME", refused),
            ("A", "A", ACCEPTED),
            ("A", "AAAA", ACCEPTED),
            ("TXT", "CNAME", ACCEPTED),
        ];
        for (has, written_beside, expected) in table {
            let mut cloudflare = Cloudflare::default();
            cloudflare.add(has, "www.example.org", "one", None);
            let beside = record(written_beside, "WWW.example.org", "two");
            let answered = written(&mut cloudflare, records.clone(), &beside);
            assert_eq!(answered, expected, "{written_beside} beside {has}");
            let elsewhere = record(written_beside, "blog.example.org", "two");
            assert_eq!(
                written(&mut cloudflare, records.clone(), &elsewhere),
                ACCEPTED
            );
        }
    }

    #[test]
    fn a_name_with_an_ns_record_takes_no_address_and_no_cname() {
        let table = [("A", 81056), ("AAAA", 81056), ("CNAME", 81056)];
        for (kind, code) in table {
            let mut cloudflare = Cloudflare::default();
            cloudflare.add("NS", "sub.example.org", "ns.example.net", None);
            let beside = record(kind, "sub.example.org", "192.0.2.1");
            let answered = written(
                &mut cloudflare,
                (Method::POST, "zones/z1/dns_records"),
                &beside,
            );
            assert_eq!(answered, (StatusCode::BAD_REQUEST, Some(code)));
        }
    }

    #[test]
    fn a_changed_record_is_compared_with_the_zones_other_records() {
        let mut cloudflare = Cloudflare::default();
        cloudflare.add("A", "www.example.org", "192.0.2.1", None);
        cloudflare.add("A", "www.example.org", "192.0.2.2", None);
        let own = (Method::PATCH, "zones/z1/dns_records/r1");
        let same = record("A", "www.example.org", "192.0.2.1");
        assert_eq!(written(&mut cloudflare, own.clone(), &same), ACCEPTED);
        let other = record("A", "www.example.org", "192.0.2.2");
        let identical = (StatusCode::BAD_REQUEST, Some(81058));
        assert_eq!(written(&mut cloudflare, own, &other), identical);
    }

    #[test]
    fn each_zone_has_its_own_records_and_settings() {
        let mut cloudflare = Cloudflare::default();
        let other = Zone::new("example.net");
        cloudflare.zones.insert("z2".to_owned(), other);
        cloudflare.add("CNAME", "www", "one", None);
        let beside = record("A", "www", "192.0.2.1");
        let records = (Method::POST, "zones/z2/dns_records");
        assert_eq!(written(&mut cloudflare, records, &beside), ACCEPTED);
        let ssl = (Method::PATCH, "zones/z2/settings/ssl");
        assert_eq!(
            written(&mut cloudflare, ssl, &json!({ "value": "full" })),
            ACCEPTED
        );
        let settings = |id: &str| cloudflare.zones[id].settings.get("ssl").cloned();
        assert_eq!(
            [settings("z1"), settings("z2")],
            [None, Some(json!("full"))]
        );
        let missing = (Method::GET, "zones/z3/dns_records");
        let (status, _) = written(&mut cloudflare, missing, &Value::Null);
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[test]
    fn a_users_repositories_are_the_tokens_users() {
        let mut github = Github::default();
        github.owners.insert("alice".to_owned(), Owner::default());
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
        let user = sent(Method::GET, &kind("alice"), &Value::Null).1;
        let organization = sent(Method::GET, &kind("example"), &Value::Null).1;
        let kinds = [user["type"].clone(), organization["type"].clone()];
        assert_eq!(kinds, [json!("User"), json!("Organization")]);
        let (status, _) = sent(Method::GET, "/orgs/alice", &Value::Null);
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    /// Returns the status of the response of Compute Engine to the action `path` with `body`, on
    /// the running instance `web`, of the type `e2-small`, and its disk `web`, of 20 GiB.
    fn acted(google: &mut Google, path: &str, body: &Value) -> StatusCode {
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
        let mut google = Google::default();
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
        let mut google = Google::default();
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
        let mut google = Google::default();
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
