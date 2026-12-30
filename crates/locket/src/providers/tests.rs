//! The components against a server in memory that answers as the vendors document it.

mod vendors;

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    path::PathBuf,
    sync::LazyLock,
};

use anyhow::{Result, anyhow};
use http_body_util::{BodyExt as _, Full};
use locket_core::{
    Address, Author, Batch, Connected, Declared, Key, Log, Outcome, Route, Switched, Target,
    load_into,
};
use locket_log::{Store, storage};
use locket_provider::run;
use locket_runtime::{Body, Outside as _};
use rand::{RngExt, SeedableRng, rngs::StdRng, seq::IndexedRandom};
use serde_json::{Value, json};
use tokio::runtime::Builder;

use self::vendors::{Server, TOKEN};
use super::{Provider, Vendor, hosts, line, records};
use crate::{
    host::simulation::build,
    nix::{self, Makes},
};

const VENDORS: [&str; 3] = ["cloudflare", "github", "google-cloud"];

const CREDENTIAL: &str = "the credential of the host";

static COMPONENTS: LazyLock<[PathBuf; 3]> = LazyLock::new(|| {
    VENDORS.map(|vendor| {
        let package = format!("locket-{vendor}");
        let file = format!("{}.wasm", package.replace('-', "_"));
        build("Cargo.toml", ["--package", &package], &file)
    })
});

/// What a provider is run with.
#[derive(Clone)]
struct Run {
    vendor: &'static str,
    resources: Value,
    deletes: Vec<String>,
    hosts: Vec<String>,
    records: Value,
    /// Whether the function runs in this process, and not as a component.
    is_native: bool,
}

impl Run {
    fn new(vendor: &'static str, resources: Value) -> Self {
        let (deletes, hosts, records) = (Vec::new(), Vec::new(), json!([]));
        Self { vendor, resources, deletes, hosts, records, is_native: false }
    }

    fn delete(&self, id: &str) -> Self {
        Self { deletes: vec![id.to_owned()], ..self.clone() }
    }

    async fn load(&self, server: &Server, shows: bool) -> Provider<Server> {
        let accounts = match self.vendor {
            "cloudflare" => &[("api", "https://api.cloudflare.com")][..],
            "github" => &[("api", "https://api.github.com")],
            _ => &[
                ("compute", "https://compute.googleapis.com"),
                ("iam", "https://iam.googleapis.com"),
                ("storage", "https://storage.googleapis.com"),
            ],
        };
        let accounts = accounts.iter().map(|(name, it)| ((*name).to_owned(), (*it).to_owned()));
        let index = VENDORS.iter().position(|it| *it == self.vendor).unwrap();
        let declared = nix::Provider {
            component: COMPONENTS[index].clone(),
            outputs: String::new(),
            accounts: accounts.collect(),
            makes: Makes::Others,
            resources: self.resources.clone(),
        };
        let outside = vendor(server, shows);
        let (name, deletes) = (self.vendor.parse().unwrap(), self.deletes.clone());
        Provider::load(name, declared, deletes, TOKEN, outside).await.unwrap()
    }

    /// Runs the provider as a command does, and returns what it prints and its result.
    async fn run(&self, server: &Server, shows: bool) -> (Vec<String>, Result<()>) {
        if self.is_native {
            return self.run_native(&vendor(server, shows)).await;
        }
        let mut provider = self.load(server, shows).await;
        let result = async {
            provider.run(|_| {}).await?;
            provider.run(|it| it.hosts = Some(self.hosts.clone())).await?;
            provider.run(|it| it.records = Some(self.records.to_string())).await
        };
        let result = result.await;
        (provider.lines, result)
    }

    async fn run_native(&self, vendor: &Vendor<Server>) -> (Vec<String>, Result<()>) {
        let declared = locket_provider::Declared {
            resources: self.resources.to_string(),
            deletes: self.deletes.clone(),
            hosts: Some(self.hosts.clone()),
            records: Some(self.records.to_string()),
        };
        let mut answers = BTreeMap::new();
        loop {
            let (declared, answered) = (declared.clone(), answers.clone());
            let (provided, request) = match self.vendor {
                "cloudflare" => run(locket_cloudflare::provide, declared, answered),
                "github" => run(locket_github::provide, declared, answered),
                _ => run(locket_google_cloud::provide, declared, answered),
            };
            let Some(request) = request else {
                let result = provided.error.map_or(Ok(()), |reason| Err(anyhow!(reason)));
                return (provided.lines, result);
            };
            let (account, path) = request.target.split_once('/').unwrap();
            let host = match account {
                "api" if self.vendor == "cloudflare" => "api.cloudflare.com".to_owned(),
                "api" => "api.github.com".to_owned(),
                service => format!("{service}.googleapis.com"),
            };
            let body =
                if request.body.is_null() { String::new() } else { request.body.to_string() };
            // As the runtime does, it sends a request again after a temporary failure.
            let (status, text) = loop {
                let request = http::Request::builder()
                    .method(request.method)
                    .uri(format!("https://{host}/{path}"))
                    .header("authorization", format!("Bearer {TOKEN}"))
                    .header("user-agent", "locket");
                let body = Full::from(body.clone()).map_err(|never| match never {});
                if let Ok(response) = vendor.send(request.body(Body::new(body)).unwrap()).await {
                    let status = response.status().as_u16();
                    break (status, response.into_body().collect().await.unwrap().to_bytes());
                }
            };
            answers.insert(
                request.number,
                (status, serde_json::from_slice(&text).unwrap_or(Value::Null)),
            );
        }
    }

    /// Prints the changes, makes them, and asserts that they are the same and complete.
    // r[provider.diff] r[provider.repeat]
    async fn deploy(&self, server: &Server) -> Vec<String> {
        let before = server.state();
        let (diff, result) = self.run(server, true).await;
        result.unwrap();
        assert_eq!(server.state(), before);
        let (lines, result) = self.run(server, false).await;
        result.unwrap();
        assert_eq!(lines, diff);

        let after = server.state();
        let (rest, result) = self.run(server, false).await;
        result.unwrap();
        let kept = lines.iter().filter(|line| line.starts_with('!'));
        assert!(rest.iter().eq(kept), "{lines:#?} {rest:#?}");
        assert_eq!(server.state(), after);
        lines
    }

    async fn error(&self, server: &Server) -> String {
        let before = server.data();
        let error = self.run(server, false).await.1.unwrap_err();
        assert_eq!(server.data(), before);
        error.root_cause().to_string()
    }
}

fn vendor(server: &Server, shows: bool) -> Vendor<Server> {
    let credential = json!(CREDENTIAL).to_string();
    let credentials = [(json!("locket:credential/server").to_string(), credential)].into();
    Vendor { outside: server.clone(), shows, credentials }
}

/// Returns the zone `example.org` with these records and an option of each kind.
fn zone(records: &Value) -> Value {
    let rules = json!([{ "expression": "true", "action": "set_config",
        "action_parameters": { "ssl": "strict" } }]);
    json!({ "zones": { "example.org": { "settings": { "ssl": "strict", "min_tls_version": "1.2" },
        "bots": { "fight_mode": true, "ai_search": "disabled" }, "records": records,
        "rules": { "http_config_settings": rules } } } })
}

fn a(name: &str, content: &str) -> Value {
    json!({ "name": name, "type": "A", "content": content, "ttl": 1, "proxied": false })
}

// r[provider.deleted] r[provider.names]
#[tokio::test(start_paused = true)]
async fn the_records_of_a_new_zone_are_deleted_by_name() {
    let server = Server::default();
    server.zone("example.org", &[a("www.example.org", "203.0.113.1")]);
    server.zone("example.net", &[a("example.net", "203.0.113.1")]);
    let txt = json!({ "name": "example.org", "type": "TXT", "content": "v=spf1 -all", "ttl": 1,
        "proxied": false });
    let mut run = Run::new("cloudflare", zone(&json!([txt])));
    run.records = json!([a("example.org", "203.0.113.7")]);
    let lines = [
        "! zone/example.net  is not declared",
        r#"~ zone/example.org  min_tls_version "1.0" -> "1.2""#,
        r#"~ zone/example.org  ssl "full" -> "strict""#,
        r#"~ zone/example.org  ai_search null -> "disabled", fight_mode false -> true"#,
        "! record/www.example.org A 203.0.113.1  is not declared",
        "+ record/example.org A 203.0.113.7",
        r#"+ record/example.org TXT "v=spf1 -all""#,
        "+ rules/example.org/http_config_settings",
        "+ rules/example.org/http_request_cache_settings",
    ];
    assert_eq!(run.deploy(&server).await, lines);

    let lines = run.delete("record/www.example.org A 203.0.113.1").deploy(&server).await;
    assert_eq!(lines[1], "- record/www.example.org A 203.0.113.1");
    assert!(
        lines[2].starts_with(r#"~ rules/example.org/http_config_settings  description "" -> "#)
    );
    assert_eq!(lines.len(), 4);

    // From now on, the zone has the declared records and no other.
    server.insert_record("example.org", &a("old.example.org", "203.0.113.1"));
    run.records = json!([a("example.org", "203.0.113.8")]);
    let lines = [
        "! zone/example.net  is not declared",
        "- record/example.org A 203.0.113.7",
        "- record/old.example.org A 203.0.113.1",
        "+ record/example.org A 203.0.113.8",
    ];
    assert_eq!(run.deploy(&server).await, lines);

    run.records = json!([a("a.badexample.org", "203.0.113.7")]);
    let error =
        "no zone in `cloudflare.zones` contains the record `a.badexample.org A 203.0.113.7`";
    assert_eq!(run.run(&server, false).await.1.unwrap_err().root_cause().to_string(), error);
    run.resources = json!({ "zones": { "example.com": zone(&json!([]))["zones"]["example.org"] } });
    assert!(run.error(&server).await.starts_with("the token does not reach a zone `example.com`"));
}

// r[provider.conflict]
#[tokio::test(start_paused = true)]
async fn a_record_that_remains_excludes_no_declared_one() {
    let server = Server::default();
    let alias = json!({ "name": "www.example.org", "type": "CNAME", "content": "example.net" });
    server.zone("example.org", &[alias]);
    let mut run = Run::new("cloudflare", zone(&json!([a("www.example.org", "203.0.113.1")])));
    let before = server.state();
    let (old, new) = ("record/www.example.org CNAME example.net", "record/www.example.org A");
    for shows in [true, false] {
        let (lines, result) = run.run(&server, shows).await;
        assert_eq!(lines, [""; 0]);
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains(old) && error.contains(new), "{error}");
        assert_eq!(server.state(), before);
    }
    let lines = run.delete(old).deploy(&server).await;
    assert!(lines.contains(&format!("- {old}")), "{lines:#?}");

    // The NS records of a delegated name exclude others, and those of the zone do not.
    let ns = |name| json!({ "name": name, "type": "NS", "content": "ns.example.net" });
    let delegated = Server::default();
    delegated.zone("example.org", &[ns("example.org"), ns("lab.example.org")]);
    let names = ["example.org", "lab.example.org"].map(|name| a(name, "203.0.113.1"));
    let declared = Run::new("cloudflare", zone(&json!(names)));
    let error = declared.error(&delegated).await;
    assert!(error.contains("`record/lab.example.org NS ns.example.net` is not"), "{error}");
    declared.delete("record/lab.example.org NS ns.example.net").deploy(&delegated).await;
    // A TXT record can have the name of any other.
    run.resources = zone(&json!([a("www.example.org", "203.0.113.1"),
        { "name": "www.example.org", "type": "TXT", "content": "text" }]));
    assert_eq!(run.deploy(&server).await, [r#"+ record/www.example.org TXT "text""#]);

    // The record of another product remains in every zone.
    let mut foreign = a("mail.example.org", "203.0.113.2");
    foreign["meta"] = json!({ "read_only": true });
    server.insert_record("example.org", &foreign);
    assert_eq!(run.deploy(&server).await, [""; 0]);
    run.resources = zone(&json!([
        { "name": "mail.example.org", "type": "CNAME", "content": "example.net" }]));
    let error = "`record/mail.example.org A 203.0.113.2` is not declared and excludes \
        `record/mail.example.org CNAME example.net`: another product of Cloudflare manages it";
    assert_eq!(run.error(&server).await, error);
}

// r[provider.schema]
#[tokio::test(start_paused = true)]
async fn a_field_that_does_not_exist_is_named() {
    let mut misspelled = project("us-central1-a", "small", 20, &["server"]);
    misspelled["machines"]["server"]["snapshot"] = 7.into();
    let mut wrong = project("us-central1-a", "small", 20, &["server"]);
    wrong["machines"]["server"]["disk"] = "20".into();
    let role = json!({ "repositories": {}, "organizations": { "lab": {
        "settings": {}, "members": { "alice": "owner" } } } });
    let mut other = zone(&json!([]));
    other["zones"]["example.org"]["setings"] = json!({});
    for (vendor, resources, path) in [
        (
            "google-cloud",
            misspelled,
            "machines.server.snapshot: unknown field `snapshot`, expected one of `name`, `type`, `disk`, \
            `snapshots`, `allowed`",
        ),
        ("google-cloud", wrong, "machines.server.disk: invalid type"),
        ("github", role, "organizations.lab.members.alice: unknown variant `owner`"),
        ("cloudflare", other, "zones.example.org.setings: unknown field `setings`"),
    ] {
        let run = Run { is_native: true, ..Run::new(vendor, resources) };
        let error = run.run(&Server::default(), true).await.1.unwrap_err().to_string();
        assert!(error.starts_with(path), "{error}");
    }
}

// r[provider.deleted] r[provider.data]
#[tokio::test(start_paused = true)]
async fn a_repository_is_deleted_by_name() {
    let server = Server::default();
    server.organization("lab", &["alice", "bob"]);
    let notes = json!({});
    let resources = json!({
        "organizations": { "lab": { "settings": { "blog": "https://example.org" },
            "members": { "Alice": "admin", "carol": "member" } } },
        "repositories": { "lab/notes": notes, "alice/old": notes } });
    let mut run = Run::new("github", resources);
    let lines = [
        r#"~ organization/lab  blog null -> "https://example.org""#,
        "+ member/lab/carol",
        "- member/lab/bob",
        "+ repository/alice/old",
        "+ repository/lab/notes",
    ];
    assert_eq!(run.deploy(&server).await, lines);

    // An archived repository changes, and is archived again.
    run.resources["repositories"]["alice/old"]["archived"] = true.into();
    assert_eq!(run.deploy(&server).await, ["~ repository/alice/old  archived false -> true"]);
    run.resources["repositories"]["alice/old"]["has_wiki"] = true.into();
    assert_eq!(run.deploy(&server).await, ["~ repository/alice/old  has_wiki false -> true"]);

    run.resources["repositories"].as_object_mut().unwrap().remove("lab/notes");
    assert_eq!(run.deploy(&server).await, ["! repository/lab/notes  is not declared"]);
    let lines = run.delete("repository/lab/notes").deploy(&server).await;
    assert_eq!(lines, ["- repository/lab/notes"]);
}

/// Returns a project with the log in the bucket `log`, and these machines.
fn project(zone: &str, ty: &str, disk: u64, machines: &[&str]) -> Value {
    let allowed = json!([{ "IPProtocol": "tcp", "ports": ["22", "443"] }]);
    let machine = json!({ "type": ty, "disk": disk, "snapshots": 7, "allowed": allowed });
    let machines = machines.iter().map(|name| ((*name).to_owned(), machine.clone()));
    json!({ "project": "example", "zone": zone, "image": "global/images/locket",
        "log": "log", "log_hosts": ["server"], "machines": machines.collect::<Value>() })
}

// r[provider.data] r[provider.deleted] r[provider.secret]
#[tokio::test(start_paused = true)]
async fn a_machine_is_deleted_by_name() {
    let (server, zone) = (Server::default(), "us-central1-a");
    let run = Run::new("google-cloud", project(zone, "small", 20, &["server"]));
    let lines = [
        "+ service-account/locket",
        "+ bucket/log",
        "+ access/log  serviceAccount:locket@example.iam.gserviceaccount.com",
        "+ firewall/server",
        "+ schedule/server",
        "+ address/server",
        "+ machine/server",
    ];
    assert_eq!(run.deploy(&server).await, lines);
    let machine = server.get("zones/us-central1-a/instances/server");
    assert_eq!(machine["metadata"]["items"][0]["value"], CREDENTIAL);
    let disk = server.get("zones/us-central1-a/disks/server");
    assert_eq!(machine["networkInterfaces"][0]["accessConfigs"][0]["natIP"], "203.0.113.7");
    assert!(disk["resourcePolicies"][0].as_str().unwrap().ends_with("/resourcePolicies/server"));

    let mut larger = project(zone, "small", 30, &["server"]);
    larger["machines"]["server"]["snapshots"] = 0.into();
    let lines = [
        r#"~ disk/server  sizeGb "20" -> "30""#,
        "~ disk/server  snapshots off",
        "- schedule/server",
    ];
    assert_eq!(Run::new("google-cloud", larger).deploy(&server).await, lines);
    let error = "`disk/server` has 30 GiB, and a disk can't become smaller than it is";
    assert_eq!(run.run(&server, false).await.1.unwrap_err().root_cause().to_string(), error);

    let none = Run::new("google-cloud", project(zone, "small", 20, &[]));
    let kept = ["machine", "disk", "address", "firewall"];
    let kept = kept.map(|kind| format!("! {kind}/server  is not declared"));
    assert_eq!(none.deploy(&server).await[..4], kept);
    let lines = none.delete("machine/server").run(&server, false).await.0;
    let after = ["- machine/server", &kept[1], "- address/server", "- firewall/server"];
    assert_eq!(lines[..4], after);
    assert_eq!(server.get("zones/us-central1-a/disks/server")["sizeGb"], "30");
}

// r[provider.data] r[provider.repeat]
#[tokio::test(start_paused = true)]
async fn a_machine_can_have_another_name_than_its_host() {
    let (server, zone) = (Server::default(), "us-central1-a");
    let none = Run::new("google-cloud", project(zone, "small", 20, &[]));
    assert_eq!(none.deploy(&server).await, ["+ bucket/log"]);
    let mut resources = project(zone, "small", 20, &["server"]);
    resources["machines"]["server"]["name"] = "lab-server".into();
    let mut run = Run::new("google-cloud", resources);
    assert!(run.deploy(&server).await.contains(&"+ machine/lab-server".to_owned()));
    let path =
        |end: &str| server.state().into_keys().find(|path| path.ends_with(end)).unwrap_or_default();
    let machine_path = path("/instances/lab-server");
    assert_eq!(server.get(&machine_path)["metadata"]["items"][0]["value"], CREDENTIAL);

    // The machine of a host that the log knows, which was made by another program.
    server.insert("storage/v1/b/log/o/manifest", json!({}));
    run.hosts = vec!["server".to_owned()];
    let schedule_path = path("/resourcePolicies/lab-server");
    let mut schedule = server.get(&schedule_path);
    schedule["snapshotSchedulePolicy"]["schedule"]["dailySchedule"]["startTime"] = "05:00".into();
    server.insert(&schedule_path, schedule);
    let data_path = path("/disks/lab-server").replace("/lab-server", "/lab-data");
    let data = format!("https://www.googleapis.com/{data_path}");
    server.insert(&data_path, json!({ "name": "lab-data", "sizeGb": "50", "selfLink": data }));
    let mut machine = server.get(&machine_path);
    machine["deletionProtection"] = true.into();
    let data = json!({ "source": data, "deviceName": "data", "autoDelete": true });
    machine["disks"].as_array_mut().unwrap().push(data.clone());
    server.insert(&machine_path, machine.clone());
    let other = "! disk/lab-data  is not declared";
    assert_eq!(run.run(&server, true).await.0, [other]);
    assert_eq!(run.deploy(&server).await, [other]);

    machine["tags"]["items"] = json!(["http-server"]);
    machine["disks"][0]["autoDelete"] = true.into();
    server.insert(&machine_path, machine);
    let firewall_path = path("/firewalls/lab-server");
    let mut firewall = server.get(&firewall_path);
    firewall["allowed"] = json!([{ "IPProtocol": "tcp", "ports": ["22"] }]);
    server.insert(&firewall_path, firewall);
    let lines = [
        r#"~ firewall/lab-server  allowed [{"IPProtocol":"tcp","ports":["22"]}] -> [{"IPProtocol":"tcp","ports":["22","443"]}]"#,
        r#"~ machine/lab-server  tags ["http-server"] -> ["http-server","lab-server"]"#,
        "~ machine/lab-server  autoDelete of persistent-disk-0 true -> false",
        other,
    ];
    assert_eq!(run.run(&server, true).await.0, lines);
    assert_eq!(run.deploy(&server).await, lines);
    assert_eq!(server.get(&machine_path)["disks"][1], data);

    run.resources = project(zone, "small", 20, &["server", "web"]);
    run.resources["machines"]["web"]["name"] = "server".into();
    assert_eq!(run.error(&server).await, "two of `machines` have the same name");
}

// r[provider.secret]
#[tokio::test(start_paused = true)]
async fn the_log_of_a_provider_contains_no_secret() {
    let server = Server::default();
    let resources = project("us-central1-a", "small", 20, &["server"]);
    let mut provider = Run::new("google-cloud", resources).load(&server, false).await;
    provider.run(|it| it.hosts = Some(Vec::new())).await.unwrap();
    provider.run(|_| {}).await.unwrap();
    let is_free = |text: &[u8]| {
        let has = |secret: &str| text.windows(secret.len()).any(|it| it == secret.as_bytes());
        !has(TOKEN) && !has(CREDENTIAL)
    };
    let mut bodies = 0;
    for event in provider.log.read(&[Key::ALL], Some(0.into())).await.events {
        let Some(value) = event.value else { continue };
        assert!(is_free(value.bytes()));
        for digest in value.blobs() {
            let blob = load_into(&provider.log, *digest, || Ok(Vec::new())).await;
            assert!(is_free(&blob.unwrap().unwrap()));
            bodies += 1;
        }
    }
    assert!(bodies > 20);

    let resources = project("us-central1-a", "none", 20, &["server"]);
    let error = Run::new("google-cloud", resources).run(&Server::default(), false).await.1;
    let error = format!("{:?}", error.unwrap_err());
    assert!(error.contains("status 400") && is_free(error.as_bytes()), "{error}");
}

// r[provider.identity]
#[tokio::test(start_paused = true)]
async fn a_host_has_one_machine() {
    const ELSEWHERE: &str = "has a machine elsewhere: declare none in this project";
    let (server, zone) = (Server::default(), "us-central1-a");
    // A log without a storage has a machine in another zone.
    let mut europe = project("europe-west1-b", "small", 20, &["server"]);
    Run::new("google-cloud", europe.clone()).deploy(&server).await;
    europe["zone"] = zone.into();
    let error = Run::new("google-cloud", europe).error(&server).await;
    assert!(error.ends_with("/instances/server` is not in the zone `us-central1-a`"), "{error}");

    let server = Server::default();
    let small = Run::new("google-cloud", project(zone, "small", 20, &["server"]));
    let none = Run::new("google-cloud", project(zone, "small", 20, &[]));
    none.deploy(&server).await;

    // The log host is down, so only the storage says that it exists.
    server.insert("storage/v1/b/log/o/manifest", json!({}));
    assert!(small.error(&server).await.ends_with(ELSEWHERE));
    // The log knows the host.
    let mut web = Run::new("google-cloud", project(zone, "small", 20, &["web"]));
    web.hosts = vec!["web".to_owned()];
    assert!(web.error(&server).await.ends_with(ELSEWHERE));
    web.hosts.clear();
    assert!(web.deploy(&server).await.contains(&"+ machine/web".to_owned()));

    // A machine that the user has deleted is made again, with its disk.
    web.hosts = vec!["web".to_owned()];
    let large = Run { resources: project(zone, "large", 20, &["web"]), ..web.clone() };
    assert!(large.error(&server).await.ends_with("/small`: declare it so, or change it"));
    server.delete_machine("web");
    let elsewhere = project("europe-west1-b", "small", 20, &["web"]);
    let elsewhere = Run { resources: elsewhere, ..web.clone() };
    assert!(elsewhere.run(&server, false).await.1.is_err());
    assert_eq!(server.get("zones/europe-west1-b/instances/web"), Value::Null);
    assert!(large.run(&server, false).await.0.contains(&"+ machine/web".to_owned()));
}

// r[provider.address]
#[tokio::test]
async fn records_need_the_address_of_every_public_host() {
    let store = Store::open(storage("memory:///", None).unwrap()).await.unwrap();
    let log = store.log(Author::Locket);
    let publish = async |host: &str, ipv4: &str| {
        let mut batch = Batch::after(log.read(&[], None).await.position);
        let ipv6 = Some("2001:db8::7".to_owned());
        batch.publish(host, Some(&Address { ipv4: Some(ipv4.to_owned()), ipv6 }));
        log.append(batch).await.unwrap();
    };
    let route = |address: &str| {
        let hosts = ["server".parse().unwrap()].into();
        (address.to_owned(), Route { hosts, target: Target::Port(8080) })
    };
    let addresses = ["example.org", "example.org/charts", "mail.example.org", "a.localhost"];
    let public = ["server", "spare"].map(|host| host.parse().unwrap()).into();
    let next = Declared { routes: addresses.map(route).into(), public, ..Declared::default() };
    let modules = [
        json!({ "name": "mail.example.org" }),
        json!({ "name": "example.org", "type": "MX", "content": "mail.example.org" }),
    ];
    // One that is no longer public does not count.
    publish("former", "203.0.113.9").await;
    publish("server", "203.0.113.7").await;
    assert_eq!(records(&log, &next, &modules).await.1, ["spare".parse().unwrap()]);

    publish("spare", "203.0.113.8").await;
    let (records, unknown) = records(&log, &next, &modules).await;
    assert_eq!(unknown, []);
    let proxied = records.iter().filter(|it| it["proxied"] == true).map(line);
    let proxied: BTreeSet<_> = proxied.collect();
    let expected = ["A 203.0.113.7", "A 203.0.113.8", "AAAA 2001:db8::7"];
    assert_eq!(proxied, expected.map(|it| format!("example.org {it}")).into());
    assert_eq!(records.len(), 9);
}

// r[provider.identity]
#[tokio::test]
async fn the_log_knows_its_hosts() {
    let store = Store::open(storage("memory:///", None).unwrap()).await.unwrap();
    let log = store.log(Author::Locket);
    let mut batch = Batch::after(log.read(&[], None).await.position);
    batch.publish("web", Some(&Connected::Connected));
    batch.publish("server", Some(&Switched { number: 1, outcome: Outcome::Switched }));
    log.append(batch).await.unwrap();
    assert_eq!(hosts(&log).await.into_iter().collect::<BTreeSet<_>>(), {
        ["server", "web"].map(str::to_owned).into()
    });
}

/// Returns a configuration of a vendor with some of a few resources, each with some value.
fn random_run(vendor: &'static str, random: &mut StdRng) -> Run {
    let mut some = |names: &[&str]| -> Vec<String> {
        let names = names.iter().filter(|_| random.random_ratio(2, 3));
        names.map(|name| (*name).to_owned()).collect()
    };
    let names = some(&["a", "b", "c", "d"]);
    let users = some(&["bob", "carol", "dave"]);
    let phases = some(&["http_request_cache_settings", "http_request_origin"]);
    let is_first = random.random();
    let resources = match vendor {
        "cloudflare" => {
            let records = names.iter().map(|name| match random.random_range(0..3) {
                0 => json!({ "name": format!("{name}.example.org"), "type": "CNAME",
                    "content": "Example.net.", "ttl": 1, "proxied": is_first }),
                _ => a(
                    &format!("{name}.example.org"),
                    ["203.0.113.1", "203.0.113.2"].choose(random).unwrap(),
                ),
            });
            let mut zones = zone(&records.collect());
            let zone = &mut zones["zones"]["example.org"];
            zone["settings"]["ssl"] = (*["strict", "full"].choose(random).unwrap()).into();
            zone["bots"]["fight_mode"] = random.random::<bool>().into();
            for phase in phases {
                let action = ["set_cache_settings", "route"].choose(random).unwrap();
                zone["rules"][phase] = json!([{ "expression": "true", "action": action }]);
            }
            zones
        }
        "github" => {
            let mut repository = |name: &String| {
                let (owner, wiki) = (
                    ["lab", "alice"][usize::from(name > &"b".to_owned())],
                    random.random::<bool>(),
                );
                (
                    format!("{owner}/{name}"),
                    json!({ "private": random.random::<bool>(),
                    "has_wiki": wiki, "archived": random.random::<bool>() }),
                )
            };
            let repositories: Value = names.iter().map(&mut repository).collect();
            let mut members: BTreeMap<_, _> = users
                .into_iter()
                .map(|user| (user, ["admin", "member"].choose(random).unwrap()))
                .collect();
            members.insert("alice".to_owned(), &"admin");
            // The repositories of a user are read if one is declared.
            let mut repositories = repositories;
            repositories["alice/z"] =
                json!({ "private": true, "has_wiki": false, "archived": false });
            json!({ "repositories": repositories, "organizations": { "lab": {
                "settings": { "blog": format!("a{}", names.concat()) }, "members": members } } })
        }
        _ => {
            let names: Vec<_> = names.iter().map(String::as_str).collect();
            let disk = random.random_range(10..13);
            let mut project = project("us-central1-a", "small", disk, &names);
            for (host, machine) in project["machines"].as_object_mut().into_iter().flatten() {
                if random.random() {
                    machine["name"] = format!("lab-{host}").into();
                }
            }
            if is_first {
                for (_, machine) in project["machines"].as_object_mut().into_iter().flatten() {
                    machine["snapshots"] = 0.into();
                    machine["allowed"] = json!([]);
                }
            }
            for bucket in users {
                project["buckets"][&bucket] = json!({ "location": "US" });
            }
            project
        }
    };
    Run::new(vendor, resources)
}

/// Deploys a configuration to what another one and changes by hand have left, with failures in
/// between, and compares the result with that of an empty account.
// r[provider.repeat] r[provider.data] r[provider.deleted]
#[test]
fn every_state_becomes_the_declared_one() {
    let number = |name: &str| env::var(name).ok().and_then(|text| text.parse::<u64>().ok());
    let start = number("SEED").unwrap_or_else(rand::random);
    let seeds = number("SEEDS").unwrap_or(if number("SEED").is_some() { 1 } else { 100 });
    for seed in (0..seeds).map(|n| start.wrapping_add(n)) {
        println!("SEED={seed}");
        let runtime =
            Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
        for vendor in VENDORS {
            // A component runs the same function, and takes more time.
            let is_native = !seed.is_multiple_of(100);
            let random = &mut StdRng::seed_from_u64(seed);
            runtime.block_on(converge(vendor, is_native, random));
        }
    }
}

async fn converge(vendor: &'static str, is_native: bool, random: &mut StdRng) {
    let empty = || {
        let server = Server::default();
        match vendor {
            "cloudflare" => server.zone("example.org", &[]),
            "github" => server.organization("lab", &["alice"]),
            _ => {}
        }
        server
    };
    let (server, old) = (empty(), Run { is_native, ..random_run(vendor, random) });
    old.deploy(&server).await;
    server.change_by_hand(vendor, random);
    let mut new = Run { is_native, ..random_run(vendor, random) };
    // A disk does not become smaller.
    let machines = new.resources.get_mut("machines").and_then(Value::as_object_mut);
    machines.into_iter().flatten().for_each(|(_, machine)| machine["disk"] = 20.into());

    // What holds data remains until it is named.
    let (before, state) = (server.data(), server.state());
    let diff = loop {
        let (lines, result) = new.run(&server, true).await;
        assert_eq!(server.state(), state);
        let Err(error) = result else { break lines };
        // A record that has to go first is named.
        let error = error.root_cause().to_string();
        new.deletes.push(error.rsplit('\'').nth(1).expect(&error).to_owned());
    };
    server.fail(Some(StdRng::from_rng(random)));
    let mut attempts = 0;
    let lines = loop {
        let (lines, result) = new.run(&server, false).await;
        attempts += 1;
        assert!(attempts < 100, "{result:#?}");
        if result.is_ok() {
            break lines;
        }
    };
    if attempts == 1 {
        assert_eq!(lines, diff);
    }
    server.fail(None);
    let after = server.data();
    assert!(before.is_subset(&after), "{before:#?} {after:#?}");
    let lines = [lines, new.deploy(&server).await].concat();

    let kept =
        lines.iter().filter_map(|line| line.strip_prefix("! ")?.strip_suffix("  is not declared"));
    new.deletes.extend(kept.map(str::to_owned));
    new.deploy(&server).await;
    // A machine that is gone no longer uses its firewall rule.
    let lines = new.deploy(&server).await;
    assert!(lines.is_empty(), "{lines:#?}");
    let other = empty();
    new.deploy(&other).await;
    let (state, expected) = (server.state(), other.state());
    // What the last machine has used remains: the service account and its access.
    let is_left = |path: &str| {
        let is_account = path.contains("/serviceAccounts/") || path.ends_with("/iam");
        is_account && !expected.contains_key(path)
    };
    let differs = |path: &&String| state.get(*path) != expected.get(*path) && !is_left(path);
    if let Some(path) = state.keys().chain(expected.keys()).find(differs) {
        assert_eq!(state.get(path), expected.get(path), "{path}");
    }
}
