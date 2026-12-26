//! Both vendors against a stand-in that keeps what it is sent in memory.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
};

use anyhow::Result;
use locket_core::{Address, App, Argument, Declared};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

use super::{Account, Send, cloudflare::Cloudflare, contains, google_cloud::GoogleCloud, records};

const CLOUDFLARE: &str = "https://api.cloudflare.com/client/v4/";

/// The lines of a run that changes nothing.
const NOTHING: [&str; 0] = [];

/// The resources of a vendor by their URLs.
#[derive(Default)]
struct Vendor {
    resources: RefCell<BTreeMap<String, Value>>,
    /// The requests that change something.
    changes: RefCell<Vec<(Method, String)>>,
    /// The number of requests until one fails.
    fails_after: Cell<Option<usize>>,
    /// The operations of Compute Engine that are not done.
    running: Cell<usize>,
}

impl Vendor {
    fn cloudflare() -> Self {
        let vendor = Self::default();
        for zone in ["example.org", "example.com"] {
            let defaults = [
                ("ssl", json!("full")),
                ("min_tls_version", json!("1.0")),
                ("browser_cache_ttl", json!(14400)),
                ("email_obfuscation", json!("on")),
            ];
            for (setting, value) in defaults {
                let url = format!("{CLOUDFLARE}zones/{zone}/settings/{setting}");
                vendor.resources.borrow_mut().insert(url, json!({ "id": setting, "value": value }));
            }
        }
        let old = json!({ "id": "1", "name": "example.org", "type": "A", "content": "203.0.113.1",
            "proxied": true, "ttl": 1 });
        let url = format!("{CLOUDFLARE}zones/example.org/dns_records/1");
        vendor.resources.borrow_mut().insert(url, old);
        vendor
    }

    fn send(&self) -> impl Send + '_ {
        async |method: Method, url: &str, body: &Value| {
            if let Some(count) = self.fails_after.get() {
                self.fails_after.set(count.checked_sub(1));
                if count == 0 {
                    return Ok((StatusCode::INTERNAL_SERVER_ERROR, json!("a planted fault")));
                }
            }
            if let Some((_, name)) = url.split_once("zones?name=") {
                return Ok((StatusCode::OK, json!({ "result": [{ "id": name }] })));
            }
            Ok(self.answer(&method, url.split('?').next().unwrap(), body))
        }
    }

    fn answer(&self, method: &Method, url: &str, body: &Value) -> (StatusCode, Value) {
        let mut resources = self.resources.borrow_mut();
        if url.ends_with("/wait") {
            self.running.set(self.running.get() - 1);
            return (StatusCode::OK, json!({ "kind": "compute#operation", "status": "DONE" }));
        }
        // A change is requested when the previous one is made.
        assert_eq!(self.running.get(), 0, "{method} {url}");
        if *method != Method::GET {
            self.changes.borrow_mut().push((method.clone(), url.to_owned()));
        }
        let found = match *method {
            Method::GET if url.ends_with("/dns_records") => {
                let records = resources.iter().filter(|(it, _)| it.starts_with(&format!("{url}/")));
                Some(records.map(|(_, record)| record.clone()).collect())
            }
            Method::GET => resources.get(url).cloned(),
            Method::DELETE => resources.remove(url),
            Method::POST => {
                let mut body = body.clone();
                let id = if url.ends_with("/dns_records") {
                    body["id"] =
                        format!("{}{}{}", body["type"], body["name"], body["content"]).into();
                    body["id"].as_str().unwrap().to_owned()
                } else if url.ends_with("/serviceAccounts") {
                    "locket@example.iam.gserviceaccount.com".to_owned()
                } else {
                    body["name"].as_str().unwrap().to_owned()
                };
                if url.ends_with("/addresses") {
                    body["address"] = "203.0.113.7".into();
                }
                let old = resources.insert(format!("{url}/{id}"), body.clone());
                assert_eq!(old, None, "`{id}` exists");
                Some(body)
            }
            _ => {
                let present = resources.entry(url.to_owned()).or_insert_with(|| json!({}));
                for (field, value) in body.as_object().unwrap() {
                    present[field] = value.clone();
                }
                Some(present.clone())
            }
        };
        // As Compute Engine returns it.
        for (url, resource) in resources.iter_mut().filter(|(url, _)| url.contains("/instances/")) {
            let ty = resource["machineType"].as_str().unwrap().rsplit('/').next().unwrap();
            resource["machineType"] = format!("{url}/machineTypes/{ty}").into();
        }
        let status = if found.is_some() { StatusCode::OK } else { StatusCode::NOT_FOUND };
        if url.starts_with(CLOUDFLARE) {
            return (status, json!({ "success": found.is_some(), "result": found }));
        }
        if *method != Method::GET && url.contains("compute") {
            self.running.set(1);
            let operation = json!({ "kind": "compute#operation", "status": "RUNNING",
                "selfLink": "https://compute.googleapis.com/operation" });
            return (status, operation);
        }
        (status, found.unwrap_or_else(|| json!({ "error": { "code": 404 } })))
    }
}

fn project(machine: &str) -> GoogleCloud {
    let (project, zone) = ("example".to_owned(), "us-central1-a".to_owned());
    let image = "projects/images/global/images/locket".to_owned();
    let machines = [("server".parse().unwrap(), machine.to_owned())].into();
    GoogleCloud { project, zone, image, machines }
}

async fn google_cloud(vendor: &Vendor, machine: &str, shows: bool) -> Result<Vec<String>> {
    let lines = RefCell::new(Vec::new());
    let print = |line| lines.borrow_mut().push(line);
    let account = Account { send: vendor.send(), shows, print: &print };
    let credential = |host: &_| Ok(format!("the credential of {host}"));
    project(machine).apply(&account, "gs://log", credential).await?;
    Ok(lines.take())
}

async fn cloudflare(vendor: &Vendor, records: &[Value], shows: bool) -> Result<Vec<String>> {
    let lines = RefCell::new(Vec::new());
    let print = |line| lines.borrow_mut().push(line);
    let account = Account { send: vendor.send(), shows, print: &print };
    let zones = ["example.org", "example.com"].map(str::to_owned).into();
    Cloudflare { zones }.apply(&account, records).await?;
    Ok(lines.take())
}

/// The records of an app and of a mail server, on a public host with this address.
fn desired(ipv4: &str) -> Vec<Value> {
    let app = |address: &str| {
        let arguments = [("address".to_owned(), Argument::Setting(address.to_owned()))].into();
        App { hosts: ["server".parse().unwrap()].into(), component: [0; 32].into(), arguments }
    };
    let apps =
        [("blog", "example.org"), ("charts", "example.org/charts"), ("notes", "a.localhost")];
    let apps = apps.map(|(name, address)| (name.parse().unwrap(), app(address))).into();
    let modules = [
        json!({ "name": "mail.example.org" }),
        json!({ "name": "example.org", "type": "MX", "content": "mail.example.org", "priority": 10,
            "ttl": 1 }),
    ];
    let address = Address { ipv4: Some(ipv4.to_owned()), ipv6: Some("2001:db8::7".to_owned()) };
    records(&Declared { apps, ..Declared::default() }, &modules, &[address])
}

// r[provider.diff] r[provider.repeat]
#[tokio::test]
async fn google_cloud_makes_what_is_missing_once() {
    let vendor = Vendor::default();
    let all = [
        "+ locket@example.iam.gserviceaccount.com",
        "+ gs://log",
        "~ gs://log for locket@example.iam.gserviceaccount.com",
        "+ firewall: every port, for that of the host",
        "+ server: address",
        "+ server: small",
    ];
    assert_eq!(google_cloud(&vendor, "small", true).await.unwrap(), all);
    assert_eq!(vendor.changes.take(), []);
    assert_eq!(google_cloud(&vendor, "small", false).await.unwrap(), all);
    assert_eq!(vendor.changes.take().len(), all.len());
    assert_eq!(google_cloud(&vendor, "small", false).await.unwrap(), NOTHING);

    let machine = |vendor: &Vendor| {
        let resources = vendor.resources.borrow();
        let machine = resources.iter().find(|(url, _)| url.ends_with("/instances/server"));
        machine.unwrap().1.clone()
    };
    let made = machine(&vendor);
    assert_eq!(made["networkInterfaces"][0]["accessConfigs"][0]["natIP"], "203.0.113.7");
    assert_eq!(made["metadata"]["items"][0]["value"], "the credential of server");
    let restarts = ["~ server: large, restarts"];
    assert_eq!(google_cloud(&vendor, "large", true).await.unwrap(), restarts);
    assert_eq!(google_cloud(&vendor, "large", false).await.unwrap(), restarts);
    assert_eq!(google_cloud(&vendor, "large", false).await.unwrap(), NOTHING);
    assert_eq!(machine(&vendor)["disks"], made["disks"]);
}

// r[provider.names]
#[tokio::test]
async fn cloudflare_has_the_desired_records_and_no_other() {
    let vendor = Vendor::cloudflare();
    let lines = cloudflare(&vendor, &desired("203.0.113.7"), true).await.unwrap();
    assert_eq!(vendor.changes.take(), []);
    let all = [
        "- example.org A 203.0.113.1",
        "+ example.org MX mail.example.org",
        "+ example.org A 203.0.113.7",
        "+ mail.example.org A 203.0.113.7",
        "+ example.org AAAA 2001:db8::7",
        "+ mail.example.org AAAA 2001:db8::7",
    ];
    assert_eq!(lines[..all.len()], all);
    // The settings of both zones.
    assert_eq!(lines.len(), all.len() + 2 * 6);
    assert!(lines.contains(&r#"~ example.com: settings/ssl {"value":"strict"}"#.to_owned()));
    assert_eq!(cloudflare(&vendor, &desired("203.0.113.7"), false).await.unwrap(), lines);
    assert_eq!(cloudflare(&vendor, &desired("203.0.113.7"), false).await.unwrap(), NOTHING);

    let proxied = |name: &str| {
        let resources = vendor.resources.borrow();
        resources.values().find(|it| it["name"] == name && it["type"] == "A").unwrap()["proxied"]
            .clone()
    };
    assert_eq!([proxied("example.org"), proxied("mail.example.org")], [json!(true), json!(false)]);
    let moved = [
        "- example.org A 203.0.113.7",
        "- mail.example.org A 203.0.113.7",
        "+ example.org A 203.0.113.8",
        "+ mail.example.org A 203.0.113.8",
    ];
    let mut lines = cloudflare(&vendor, &desired("203.0.113.8"), false).await.unwrap();
    lines.sort_by_key(|line| line.starts_with('+'));
    assert_eq!(lines, moved);
    let error = cloudflare(&vendor, &[json!({ "name": "a.badexample.org" })], false).await;
    assert_eq!(
        error.unwrap_err().to_string(),
        "\"a.badexample.org\" is in none of the zones: add its zone to `cloudflare.zones`"
    );
}

// r[provider.data]
#[tokio::test]
async fn an_interrupted_run_is_completed_by_the_next_one() {
    let (complete, zones) = (Vendor::default(), Vendor::cloudflare());
    google_cloud(&complete, "small", false).await.unwrap();
    cloudflare(&zones, &desired("203.0.113.7"), false).await.unwrap();
    for requests in 0.. {
        let (vendor, records) = (Vendor::default(), Vendor::cloudflare());
        vendor.fails_after.set(Some(requests));
        records.fails_after.set(Some(requests));
        let made = google_cloud(&vendor, "small", false).await.is_ok();
        let named = cloudflare(&records, &desired("203.0.113.7"), false).await.is_ok();
        if made && named {
            assert!(requests > 20);
            break;
        }
        vendor.fails_after.set(None);
        records.fails_after.set(None);
        // Compute Engine has completed what it was asked for.
        vendor.running.set(0);
        google_cloud(&vendor, "small", false).await.unwrap();
        cloudflare(&records, &desired("203.0.113.7"), false).await.unwrap();
        assert_eq!(vendor.resources, complete.resources);
        assert_eq!(records.resources, zones.resources);
        assert!(vendor.changes.take().iter().all(|(method, _)| *method != Method::DELETE));
    }
}

#[test]
fn a_resource_can_have_more_fields_and_another_order() {
    let present = json!({ "a": [{ "b": 1, "c": 2 }, { "b": 3 }], "d": null });
    assert!(contains(&present, &json!({ "a": [{ "b": 3 }, { "b": 1 }] })));
    assert!(!contains(&present, &json!({ "a": [{ "b": 3 }] })));
    assert!(!contains(&Value::Null, &json!({ "a": 1 })));
}
