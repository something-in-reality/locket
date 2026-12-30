//! Both vendors against a stand-in that keeps what it is sent in memory.

use std::{
    collections::BTreeMap,
    future::pending,
    io,
    sync::{Arc, Mutex},
};

use anyhow::Result;
use bytes::Bytes;
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt as _, Full};
use jiff::Timestamp;
use locket_core::{
    Address, AppendError, Author, Batch, Command, Connected, Declared, Digest, Key, Log, Outcome,
    Output, Page, Position, Route, SecretKey, Switched, Target,
};
use locket_log::{Store, storage};
use locket_runtime::{Body, Outside};
use serde_json::{Value, json};
use tokio::io::AsyncRead;

use super::{Account, cloudflare, contains, google_cloud, line, records};
use crate::{
    deploy::Locket,
    nix::{Configuration, Nix},
};

/// The requests of a run that changes nothing.
const NOTHING: [&str; 0] = [];

#[derive(Clone, Default)]
struct Vendor(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    /// The resources by their URLs.
    resources: BTreeMap<String, Value>,
    /// The requests that change something: the method and the last segments of the URL.
    changes: Vec<String>,
    /// The number of requests until one fails.
    fails_after: Option<usize>,
    /// Whether Compute Engine still makes a change.
    is_busy: bool,
}

impl Outside for Vendor {
    async fn send(&self, request: Request<Body>) -> io::Result<Response<Body>> {
        let (head, body) = request.into_parts();
        let request = Request::from_parts(head, body.collect().await?.to_bytes());
        assert_eq!(request.headers()["authorization"], "Bearer token");
        assert!(request.method() != Method::GET || request.body().is_empty());
        let body = serde_json::from_slice(request.body()).unwrap_or(Value::Null);
        let url = request.uri().to_string();
        let mut state = self.0.lock().unwrap();
        let (status, answer) = match state.fails_after {
            Some(0) => (StatusCode::INTERNAL_SERVER_ERROR, json!("a planted fault")),
            after => {
                state.fails_after = after.map(|it| it - 1);
                state.answer(request.method(), &url, &body)
            }
        };
        let answer = Full::new(Bytes::from(answer.to_string())).map_err(|never| match never {});
        let mut response = Response::new(Body::new(answer));
        *response.status_mut() = status;
        Ok(response)
    }

    fn run(&self, _: Command) -> impl Future<Output = Output> + Send {
        pending()
    }

    fn now(&self) -> Timestamp {
        unimplemented!()
    }

    fn seed(&self) -> [u8; 32] {
        unimplemented!()
    }
}

impl State {
    fn answer(&mut self, method: &Method, url: &str, body: &Value) -> (StatusCode, Value) {
        if url.ends_with("/wait") {
            self.is_busy = false;
            return (StatusCode::OK, json!({ "kind": "compute#operation", "status": "DONE" }));
        }
        // A change is requested when the previous one is made.
        assert!(!self.is_busy, "{method} {url}");
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        if *method != Method::GET {
            let last: Vec<_> = path.rsplit('/').take(3).collect();
            self.changes.push(format!("{method} {}/{}/{}", last[2], last[1], last[0]));
        }
        let below = |collection: &str| {
            let all = self.resources.iter();
            let all =
                all.filter(|(it, _)| it.rsplit_once('/').is_some_and(|it| it.0 == collection));
            all.map(|(_, it)| it.clone()).collect::<Vec<_>>()
        };
        let found = match *method {
            Method::GET if path.ends_with("/zones") || path.ends_with("/dns_records") => {
                Some(below(path).into())
            }
            Method::GET if path.ends_with("/o") => Some(json!({ "items": below(path) })),
            Method::GET if path.contains("/aggregated/") => {
                let name = query.strip_prefix("filter=name%3D").unwrap();
                let kind = path.rsplit('/').next().unwrap();
                let end = format!("/{kind}/{name}");
                let all = self.resources.iter().filter(|(url, _)| url.ends_with(&end));
                let all: Vec<_> = all.map(|(_, it)| it.clone()).collect();
                let found =
                    if all.is_empty() { json!({ "warning": {} }) } else { json!({ kind: all }) };
                Some(json!({ "items": { "a": { "warning": {} }, "b": found } }))
            }
            // A policy is there with its bucket.
            Method::GET if path.ends_with("/iam") && !self.resources.contains_key(path) => {
                let bucket = self.resources.get(path.trim_end_matches("/iam"));
                bucket.map(|_| json!({ "etag": "CAE=", "bindings": [] }))
            }
            Method::GET => self.resources.get(path).cloned(),
            Method::DELETE => self.resources.remove(path),
            Method::POST => {
                let mut body = body.clone();
                let id = if path.ends_with("/dns_records") {
                    line(&body).replace([' ', '/'], "-")
                } else if path.ends_with("/serviceAccounts") {
                    "locket@example.iam.gserviceaccount.com".to_owned()
                } else {
                    body["name"].as_str().unwrap().to_owned()
                };
                body["id"] = id.as_str().into();
                if path.ends_with("/addresses") {
                    body["address"] = "203.0.113.7".into();
                    body["status"] = "RESERVED".into();
                }
                if let Some(ty) = body["machineType"].as_str() {
                    body["machineType"] = format!("https://compute.googleapis.com/{ty}").into();
                }
                let old = self.resources.insert(format!("{path}/{id}"), body.clone());
                assert_eq!(old, None, "`{id}` exists");
                Some(body)
            }
            _ => {
                self.resources.insert(path.to_owned(), body.clone());
                Some(body.clone())
            }
        };
        let status = if found.is_some() { StatusCode::OK } else { StatusCode::NOT_FOUND };
        if path.contains("cloudflare") {
            return (status, json!({ "success": found.is_some(), "result": found }));
        }
        if *method != Method::GET && path.contains("compute") {
            self.is_busy = true;
            let operation = json!({ "kind": "compute#operation", "status": "RUNNING",
                "selfLink": "https://compute.googleapis.com/operation" });
            return (status, operation);
        }
        (status, found.unwrap_or_else(|| json!({ "error": { "code": 404 } })))
    }
}

impl Vendor {
    /// An account at Cloudflare with three zones, of which the locket uses one.
    fn cloudflare() -> Self {
        let mut resources = BTreeMap::new();
        for zone in ["example.org", "example.com", "example.net"] {
            let url = format!("https://api.cloudflare.com/client/v4/zones/{zone}");
            let old = json!({ "id": "old", "name": zone, "type": "A", "content": "203.0.113.1",
                "proxied": true });
            resources.insert(format!("{url}/dns_records/old"), old);
            resources.insert(url, json!({ "id": zone, "name": zone }));
        }
        Self(Arc::new(Mutex::new(State { resources, ..State::default() })))
    }

    fn account(&self, shows: bool) -> Account<Self> {
        Account { outside: self.clone(), authorization: "Bearer token".to_owned(), shows }
    }

    fn changes(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap().changes)
    }

    fn resources(&self) -> BTreeMap<String, Value> {
        self.0.lock().unwrap().resources.clone()
    }

    fn fail_after(&self, requests: Option<usize>) {
        let mut state = self.0.lock().unwrap();
        (state.fails_after, state.is_busy) = (requests, false);
    }

    /// Makes `server`, which has the log, and returns the requests that change something.
    async fn google_cloud(&self, zone: &str, ty: &str, shows: bool) -> Result<Vec<String>> {
        self.machines(&json!({ "server": ty }), zone, Silent, shows).await
    }

    async fn machines(
        &self,
        machines: &Value,
        zone: &str,
        log: impl Log,
        shows: bool,
    ) -> Result<Vec<String>> {
        let configuration = json!({
            "log": { "hosts": ["server"], "storage": "gs://log", "mirrors": [] },
            "hosts": { "server": { "platform": "" }, "web": { "platform": "" } },
            "google-cloud": { "project": "example", "zone": zone, "machines": machines,
                "image": "projects/images/global/images/locket" },
        });
        let declared: Configuration = serde_json::from_value(configuration).unwrap();
        let (key, nix) = (SecretKey::from_bytes(&[1; 32]), Nix::new().unwrap());
        let locket = Locket { key, nix, declared, log };
        let project = locket.declared.google_cloud.as_ref().unwrap();
        google_cloud::apply(&self.account(shows), project, &locket).await?;
        Ok(self.changes())
    }

    /// Opens the log for the first time, which creates an object.
    fn open_log(&self) {
        let url = "https://storage.googleapis.com/storage/v1/b/log/o/manifest".to_owned();
        self.0.lock().unwrap().resources.insert(url, json!({ "name": "manifest" }));
    }

    /// Deletes the machines, as a user does.
    fn delete_machines(&self) {
        self.0.lock().unwrap().resources.retain(|url, _| !url.contains("/instances/"));
    }

    async fn records(&self, ipv4: &str, shows: bool) -> Result<Vec<String>> {
        cloudflare::apply(&self.account(shows), &desired(ipv4)).await?;
        Ok(self.changes())
    }
}

/// The log while its host is not running.
struct Silent;

impl Log for Silent {
    fn ordered(&self) -> Self {
        Self
    }

    fn read(&self, _: &[Key], _: Option<Position>) -> impl Future<Output = Page> + Send {
        pending()
    }

    fn append(&self, _: Batch) -> impl Future<Output = Result<Position, AppendError>> + Send {
        pending()
    }

    fn store(&self, _: impl AsyncRead + Send) -> impl Future<Output = io::Result<Digest>> + Send {
        pending()
    }

    fn load(
        &self,
        _: Digest,
        _: u64,
    ) -> impl Future<Output = Option<impl AsyncRead + Send>> + Send {
        pending::<Option<tokio::io::Empty>>()
    }
}

#[tokio::test]
async fn a_bucket_keeps_its_other_members() {
    let (vendor, zone) = (Vendor::default(), "us-central1-a");
    let bucket = "https://storage.googleapis.com/storage/v1/b/log";
    // The role has another member, and one of the owners has another role.
    let policy = json!({ "etag": "CAI=", "version": 3, "bindings": [
        { "role": "roles/storage.objectUser", "members": ["serviceAccount:old@example.org"] },
        { "role": "roles/storage.admin", "members": ["user:alice@example.org"],
            "condition": { "expression": "true" } } ] });
    let present =
        [(bucket.to_owned(), json!({ "name": "log" })), (format!("{bucket}/iam"), policy.clone())];
    vendor.0.lock().unwrap().resources.extend(present);
    vendor.google_cloud(zone, "small", false).await.unwrap();
    let after = vendor.resources()[&format!("{bucket}/iam")].clone();
    assert_eq!([&after["etag"], &after["version"]], [&policy["etag"], &policy["version"]]);
    let bindings = after["bindings"].as_array().unwrap();
    assert_eq!(bindings[..2], policy["bindings"].as_array().unwrap()[..]);
    assert_eq!(
        bindings[2]["members"],
        json!(["serviceAccount:locket@example.iam.gserviceaccount.com"])
    );
    assert_eq!(bindings.len(), 3);

    // Cloud Storage joins the bindings of a role.
    let all =
        ["serviceAccount:old@example.org", "serviceAccount:locket@example.iam.gserviceaccount.com"];
    let joined = json!({ "bindings": [{ "role": "roles/storage.objectUser", "members": all }] });
    vendor.0.lock().unwrap().resources.insert(format!("{bucket}/iam"), joined);
    assert_eq!(vendor.google_cloud(zone, "small", false).await.unwrap(), NOTHING);
}

/// The records of apps, services and a mail server, on a public host with this address.
fn desired(ipv4: &str) -> Vec<Value> {
    let route = |address: &str| {
        let hosts = ["server".parse().unwrap()].into();
        (address.to_owned(), Route { hosts, target: Target::Port(8080) })
    };
    let addresses =
        ["example.org", "example.org/charts", "mail.example.org", "a.localhost", "mylocalhost"];
    let routes = addresses.map(route).into();
    let modules = [
        json!({ "name": "mail.example.org" }),
        json!({ "name": "example.org", "type": "MX", "content": "mail.example.org", "priority": 10 }),
    ];
    let address = Address { ipv4: Some(ipv4.to_owned()), ipv6: Some("2001:db8::7".to_owned()) };
    let mut records = records(&Declared { routes, ..Declared::default() }, &modules, &[address]);
    // Only the name `localhost` itself is private.
    assert_eq!(records.extract_if(.., |it| it["name"] == "mylocalhost").count(), 2);
    records
}

// r[provider.diff] r[provider.repeat]
#[tokio::test]
async fn google_cloud_makes_what_is_missing_once() {
    let (vendor, zone) = (Vendor::default(), "us-central1-a");
    assert_eq!(vendor.google_cloud(zone, "small", true).await.unwrap(), NOTHING);
    let changes = [
        "POST projects/example/serviceAccounts",
        "POST storage/v1/b",
        "PUT b/log/iam",
        "POST example/global/firewalls",
        "POST regions/us-central1/addresses",
        "POST zones/us-central1-a/instances",
    ];
    assert_eq!(vendor.google_cloud(zone, "small", false).await.unwrap(), changes);
    assert_eq!(vendor.google_cloud(zone, "small", false).await.unwrap(), NOTHING);

    let resources = vendor.resources();
    let machine = resources.iter().find(|(url, _)| url.ends_with("/instances/server")).unwrap().1;
    assert_eq!(machine["networkInterfaces"][0]["accessConfigs"][0]["natIP"], "203.0.113.7");
    let credential = machine["metadata"]["items"][0]["value"].as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(credential).unwrap()["name"], "server");
}

// r[provider.identity]
#[tokio::test]
async fn a_host_has_one_machine() {
    let vendor = Vendor::default();
    vendor.google_cloud("us-central1-a", "small", false).await.unwrap();
    let before = vendor.resources();
    for (zone, ty) in [("europe-west1-b", "small"), ("us-central1-a", "large")] {
        let error = vendor.google_cloud(zone, ty, false).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "`server` is `https://compute.googleapis.com/zones/us-central1-a/machineTypes/small`: \
             declare it so, or change it"
        );
        assert_eq!(vendor.resources(), before);
    }
}

const ELSEWHERE: &str = "has a machine elsewhere: declare none in this project";

// r[provider.identity]
#[tokio::test]
async fn a_log_host_that_runs_elsewhere_gets_no_machine() {
    // It is down, so only the storage says that it exists.
    let vendor = Vendor::default();
    vendor.open_log();
    let error = vendor.google_cloud("us-central1-a", "small", false).await.unwrap_err();
    assert_eq!(error.to_string(), format!("`server` {ELSEWHERE}"));
    assert!(
        vendor.resources().keys().all(|url| !url.contains("/zones/") && !url.contains("/regions/"))
    );

    // The machine that it has uses an address with its name.
    let url =
        "https://compute.googleapis.com/compute/v1/projects/example/regions/x/addresses/server";
    let address = json!({ "name": "server", "status": "IN_USE" });
    vendor.0.lock().unwrap().resources.insert(url.to_owned(), address);
    let error = vendor.google_cloud("us-central1-a", "small", false).await.unwrap_err();
    assert_eq!(error.to_string(), format!("`server` {ELSEWHERE}"));
}

// r[provider.identity]
#[tokio::test]
async fn a_deleted_machine_is_made_again() {
    let vendor = Vendor::default();
    vendor.google_cloud("us-central1-a", "small", false).await.unwrap();
    vendor.open_log();
    assert_eq!(vendor.google_cloud("us-central1-a", "small", false).await.unwrap(), NOTHING);
    vendor.delete_machines();
    let changes = ["POST regions/europe-west1/addresses", "POST zones/europe-west1-b/instances"];
    assert_eq!(vendor.google_cloud("europe-west1-b", "large", false).await.unwrap(), changes);
}

// r[provider.identity]
#[tokio::test]
async fn a_host_that_the_log_knows_gets_no_machine() {
    let store = Store::open(storage("memory:///", None).unwrap()).await.unwrap();
    let (log, vendor) = (store.log(Author::Locket), Vendor::default());
    vendor.open_log();
    let make = async |shows| {
        vendor.machines(&json!({ "web": "small" }), "us-central1-a", log.clone(), shows).await
    };
    let publish = async |connected: Option<&Connected>, switched: Option<&Switched>| {
        let mut batch = Batch::after(log.read(&[], None).await.position);
        batch.publish("web", connected);
        batch.publish("web", switched);
        log.append(batch).await.unwrap();
    };
    let switched = Switched { number: 1, outcome: Outcome::Switched };
    for (connected, switched) in [(Some(&Connected::Connected), None), (None, Some(&switched))] {
        publish(connected, switched).await;
        assert_eq!(make(false).await.unwrap_err().to_string(), format!("`web` {ELSEWHERE}"));
    }

    publish(None, None).await;
    vendor.changes();
    let changes = ["POST regions/us-central1/addresses", "POST zones/us-central1-a/instances"];
    assert_eq!(make(false).await.unwrap(), changes);
}

// r[provider.diff] r[provider.repeat] r[provider.names]
#[tokio::test]
async fn cloudflare_has_the_desired_records_and_no_other() {
    let vendor = Vendor::cloudflare();
    let before = vendor.resources();
    assert_eq!(vendor.records("203.0.113.7", true).await.unwrap(), NOTHING);
    let changes = vendor.records("203.0.113.7", false).await.unwrap();
    assert_eq!(changes[0], "DELETE example.org/dns_records/old");
    // A mail server and two names with two addresses, and the rules.
    assert_eq!(changes[1..6], ["POST zones/example.org/dns_records"; 5]);
    assert_eq!(changes[6], "PUT phases/http_config_settings/entrypoint");
    assert_eq!(changes[7], "PUT phases/http_request_cache_settings/entrypoint");
    assert_eq!(changes.len(), 8);
    assert_eq!(vendor.records("203.0.113.7", false).await.unwrap(), NOTHING);

    let after = vendor.resources();
    assert!(before.iter().all(|(url, it)| url.contains("example.org") || after[url] == *it));
    let proxied = after.values().filter(|it| it["proxied"] == true).map(line);
    let proxied: Vec<_> = proxied.filter(|line| line.starts_with("example.org")).collect();
    assert_eq!(proxied, ["example.org A 203.0.113.7", "example.org AAAA 2001:db8::7"]);

    // The host has moved.
    let changes = vendor.records("203.0.113.8", false).await.unwrap();
    assert_eq!(changes.iter().filter(|it| it.starts_with("DELETE")).count(), 2);
    assert_eq!(changes.iter().filter(|it| it.starts_with("POST")).count(), 2);
    assert_eq!(changes.len(), 4);

    let other = [json!({ "name": "a.badexample.org", "type": "A", "content": "203.0.113.7" })];
    assert_eq!(
        cloudflare::apply(&vendor.account(false), &other).await.unwrap_err().to_string(),
        "the token in `cloudflare.secret` does not reach the zone of `a.badexample.org A 203.0.113.7`"
    );
}

// r[provider.address]
#[tokio::test]
async fn records_change_when_every_public_host_has_an_address() {
    let store = Store::open(storage("memory:///", None).unwrap()).await.unwrap();
    let (log, vendor) = (store.log(Author::Locket), Vendor::cloudflare());
    let publish = async |host, ipv4: &str| {
        let mut batch = Batch::after(log.read(&[], None).await.position);
        batch.publish(host, Some(&Address { ipv4: Some(ipv4.to_owned()), ipv6: None }));
        log.append(batch).await.unwrap();
    };
    let names = async |public: &[&str], modules: &[Value]| {
        let public = public.iter().map(|host| host.parse().unwrap()).collect();
        let next = Declared { public, ..Declared::default() };
        super::names(Some(&vendor.account(false)), &log, &next, modules).await?;
        anyhow::Ok(vendor.changes().into_iter().filter(|it| !it.contains("phases")).count())
    };
    let mail = [json!({ "name": "mail.example.org" })];

    // A locket without a public host has the records with a type.
    let text = [json!({ "name": "example.org", "type": "TXT", "content": "\"v=spf1 -all\"" })];
    assert_eq!(names(&[], &text).await.unwrap(), 2);

    // The address of `spare` is not known yet, and one that is no longer public does not count.
    publish("former", "203.0.113.9").await;
    publish("server", "203.0.113.7").await;
    let before = vendor.resources();
    let error = names(&["server", "spare"], &mail).await.unwrap_err().to_string();
    assert_eq!(error, "the public host `spare` has no address yet: run `locket deploy` again");
    assert_eq!(vendor.resources(), before);

    publish("spare", "203.0.113.8").await;
    assert_eq!(names(&["server", "spare"], &mail).await.unwrap(), 3);
}

// r[provider.data]
#[tokio::test]
async fn an_interrupted_run_is_completed_by_the_next_one() {
    let (machines, names) = (Vendor::default(), Vendor::cloudflare());
    let make =
        async |machines: &Vendor| machines.google_cloud("us-central1-a", "small", false).await;
    let count = make(&machines).await.unwrap().len();
    names.records("203.0.113.7", false).await.unwrap();
    for requests in 0.. {
        let (google, cloudflare) = (Vendor::default(), Vendor::cloudflare());
        google.fail_after(Some(requests));
        cloudflare.fail_after(Some(requests));
        let first = make(&google).await;
        let pointed = cloudflare.records("203.0.113.7", false).await;
        // Compute Engine completes what it was asked for.
        google.fail_after(None);
        cloudflare.fail_after(None);
        make(&google).await.unwrap();
        cloudflare.records("203.0.113.7", false).await.unwrap();
        assert_eq!(google.resources(), machines.resources());
        assert_eq!(cloudflare.resources(), names.resources());
        if first.is_ok() && pointed.is_ok() {
            assert!(requests > 2 * count);
            break;
        }
    }
}

#[test]
fn a_resource_can_have_more_fields_and_another_order() {
    let present = json!({ "a": [{ "b": 1, "c": 2 }, { "b": 3 }], "d": null });
    assert!(contains(&present, &json!({ "a": [{ "b": 3 }, { "b": 1 }] })));
    assert!(!contains(&present, &json!({ "a": [{ "b": 3 }] })));
    assert!(!contains(&Value::Null, &json!({ "a": 1 })));
}

#[test]
fn a_misspelled_field_is_named() {
    let configuration = json!({ "log": { "hosts": [], "storage": "", "mirrors": [] }, "hosts": {},
        "google-cloud": { "project": "example", "zones": "us-central1-a" } });
    let error = serde_json::from_value::<Configuration>(configuration).err().unwrap().to_string();
    assert!(error.contains("unknown field `zones`"), "{error}");
}
