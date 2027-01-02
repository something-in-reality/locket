//! The components against a server in memory that answers as the vendors document it.

mod vendors;

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    path::PathBuf,
    sync::LazyLock,
    time::Duration,
};

use anyhow::{Result, anyhow};
use http_body_util::{BodyExt as _, Full};
use locket_core::{
    Address, Author, Batch, Connected, Declared, Key, Log, Outcome, Record as _, Route, Switched,
    Target, load_into,
};
use locket_log::{Store, storage};
use locket_provider::{Provided, run};
use locket_runtime::{Body, Outside as _};
use rand::{RngExt, SeedableRng, rngs::StdRng, seq::IndexedRandom};
use serde_json::{Value, json};
use tokio::{runtime::Builder, select, time::Instant};

use self::vendors::{Server, TOKEN};
use super::{PATIENCE, Provider, UNREACHABLE, Vendor, hosts, line, records};
use crate::{
    host::simulation::build,
    nix::{self, Makes},
};

const VENDORS: [&str; 3] = ["cloudflare", "github", "google-cloud"];

/// The fields of a change that its line has under another name.
const RENAMED: [&str; 5] = ["value", "status", "disks", "resourcePolicies", "bindings"];

/// The fields of a new resource that its id contains, or that a vendor sets.
const OF_VENDOR: [&str; 20] = [
    "name",
    "type",
    "content",
    "data",
    "id",
    "meta",
    "phase",
    "kind",
    "selfLink",
    "address",
    "sizeGb",
    "full_name",
    "archived",
    "has_wiki",
    "has_issues",
    "has_projects",
    "login",
    "is_invited",
    "etag",
    "accountId",
];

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

    fn provider(&self, server: &Server, shows: bool) -> Provider<Server> {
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
        let described = nix::Provider {
            component: COMPONENTS[index].clone(),
            derivation: PathBuf::new(),
            accounts: accounts.collect(),
            makes: Makes::Others,
            resources: self.resources.clone(),
        };
        let (name, deletes) = (self.vendor.parse().unwrap(), self.deletes.clone());
        let (token, vendor) = (TOKEN.to_owned(), vendor(server, shows));
        Provider { name, described, token, deletes, vendor }
    }

    /// Runs the provider as a command does, and returns what it prints and its result. The lines of a
    /// deployment that fails are those of `locket diff`.
    async fn run(&self, server: &Server, shows: bool) -> (Vec<String>, Result<()>) {
        if self.is_native {
            let (lines, result) = self.run_native(&vendor(server, true)).await;
            if shows || result.is_err() {
                return (lines, result);
            }
            return (lines, self.run_native(&vendor(server, false)).await.1);
        }
        let (provider, records) = (self.provider(server, shows), self.records.to_string());
        let (hosts, records) = (Some(&*self.hosts), Some(&*records));
        if shows {
            return provider.follow(true, hosts, records).await;
        }
        match provider.run(hosts, records).await {
            Ok(lines) => (lines, Ok(())),
            Err(error) => (Vec::new(), Err(error)),
        }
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
        for (path, resource) in &after {
            let old = before.get(path).unwrap_or(&Value::Null);
            for (field, value) in resource.as_object().into_iter().flatten() {
                let field = &**field;
                let is_named = lines.iter().any(|line| line.contains(&format!(" {field} ")));
                let is_of_vendor = old.is_null() && OF_VENDOR.contains(&field);
                let is_same = &old[field] == value;
                assert!(
                    is_named || is_of_vendor || is_same || RENAMED.contains(&field),
                    "{field} of {path} changes: {lines:#?}"
                );
            }
        }
        let (rest, result) = self.run(server, false).await;
        result.unwrap();
        let kept = lines.iter().filter(|line| line.starts_with('!'));
        assert!(rest.iter().eq(kept), "{lines:#?} {rest:#?}");
        assert_eq!(server.state(), after);
        lines
    }

    /// Returns the lines of [`deploy`](Self::deploy), without the fields of a new resource.
    async fn deploy_briefly(&self, server: &Server) -> Vec<String> {
        let lines = self.deploy(server).await.into_iter();
        let brief = |line: String| match line.split_once("  ") {
            Some((id, _)) if line.starts_with('+') => id.to_owned(),
            _ => line,
        };
        lines.map(brief).collect()
    }

    /// Returns the error of a deployment, which has changed nothing. `locket diff` prints the same.
    // r[provider.first] r[provider.diff]
    async fn error(&self, server: &Server) -> String {
        let before = server.state();
        let (diff, shown) = self.run(server, true).await;
        let (_, error) = self.run(server, false).await;
        let [shown, error] = [shown, error].map(|it| it.unwrap_err().root_cause().to_string());
        assert_eq!(error, shown, "{diff:#?}");
        assert_eq!(server.state(), before);
        error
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

const MARK: &str = "_locket.example.org TXT \"Locket deletes the records and rules of this zone \
    that are not declared\"";

// r[provider.deleted] r[provider.names]
#[tokio::test(start_paused = true)]
async fn what_a_new_zone_contains_is_deleted_by_name() {
    let server = Server::default();
    server.zone("example.org", &[a("www.example.org", "203.0.113.1")]);
    server.zone("example.net", &[a("example.net", "203.0.113.1")]);
    let path = "client/v4/zones/example.org/rulesets/http_request_firewall_custom";
    let rule = json!({ "action": "block", "expression": "true" });
    server.insert(
        path,
        json!({ "id": "http_request_firewall_custom", "kind": "zone",
        "phase": "http_request_firewall_custom", "description": "", "rules": [rule] }),
    );
    let txt = json!({ "name": "example.org", "type": "TXT", "content": "v=spf1 -all", "ttl": 1,
        "proxied": false });
    let mut run = Run::new("cloudflare", zone(&json!([txt])));
    run.records = json!([a("example.org", "203.0.113.7")]);
    let (net, www, rules) = (
        "! zone/example.net  is not declared",
        "record/www.example.org A 203.0.113.1",
        "rules/example.org/http_request_firewall_custom",
    );
    let lines = [
        net,
        r#"~ zone/example.org  min_tls_version "1.0" -> "1.2""#,
        r#"~ zone/example.org  ssl "full" -> "strict""#,
        r#"~ zone/example.org  ai_search null -> "disabled", fight_mode false -> true"#,
        "+ record/example.org A 203.0.113.7",
        r#"+ record/example.org TXT "v=spf1 -all""#,
        &format!("! {www}  is not declared"),
        "+ rules/example.org/http_config_settings",
        &format!("! {rules}  is not declared"),
    ];
    assert_eq!(run.deploy_briefly(&server).await, lines);

    run.deletes = vec![www.to_owned()];
    assert_eq!(
        run.deploy(&server).await[1..],
        [format!("- {www}"), format!("! {rules}  is not declared")]
    );
    run.deletes = vec![rules.to_owned()];
    assert_eq!(run.deploy(&server).await[1..], [format!("+ record/{MARK}"), format!("- {rules}")]);
    run.deletes.clear();

    // From now on, the zone has what is declared and nothing else.
    server.insert_record("example.org", &a("old.example.org", "203.0.113.1"));
    run.records = json!([a("example.org", "203.0.113.8")]);
    let lines = [
        net,
        r#"~ record/example.org A 203.0.113.7  content "203.0.113.7" -> "203.0.113.8""#,
        "- record/old.example.org A 203.0.113.1",
    ];
    assert_eq!(run.deploy(&server).await, lines);

    // Without its mark, the zone is a new one again.
    let mark = server.state().into_iter().find(|(_, it)| it["name"] == "_locket.example.org");
    server.remove(&mark.unwrap().0);
    server.insert_record("example.org", &a("old.example.org", "203.0.113.1"));
    let old = "! record/old.example.org A 203.0.113.1  is not declared";
    assert_eq!(run.deploy(&server).await, [net, old]);

    run.records = json!([a("a.badexample.org", "203.0.113.7")]);
    let error = run.error(&server).await;
    assert!(error.starts_with("the record `a.badexample.org A 203.0.113.7` is not in"), "{error}");
    run.resources = json!({ "zones": { "example.com": zone(&json!([]))["zones"]["example.org"] } });
    assert!(run.error(&server).await.starts_with("the token does not reach a zone `example.com`"));
}

// r[provider.repeat]
#[tokio::test(start_paused = true)]
async fn a_record_has_one_form() {
    let server = Server::default();
    let caa = |tag: &str, value: &str| {
        json!({ "name": "example.org", "type": "CAA",
            "data": { "flags": 0, "tag": tag, "value": value } })
    };
    let mx = |priority: u32| {
        json!({ "name": "example.org", "type": "MX", "content": "mx.example.net",
            "priority": priority })
    };
    let caas = [caa("issue", "letsencrypt.org"), caa("iodef", "mailto:alice@example.org")];
    let alias = json!({ "name": "www.example.org", "type": "CNAME", "content": "example.net",
        "ttl": 60, "proxied": true });
    let text = |content: &str| json!({ "name": "example.org", "type": "TXT", "content": content });
    let srv = |target: &str| {
        json!({ "name": "_sip._tcp.example.org", "type": "SRV",
            "data": { "priority": 0, "weight": 5, "port": 5060, "target": target } })
    };
    let quoted = text(r#""say \" ""#);
    let present = [alias, text(r#""v=spf1" " -all""#), srv("sip.example.org")];
    server.zone("example.org", &[&present[..], &caas, &[mx(20)]].concat());
    // Email Routing manages this record.
    let mut foreign = json!({ "name": "example.org", "type": "MX", "content": "route.example.net",
        "priority": 5 });
    foreign["meta"] = json!({ "read_only": true });
    server.insert_record("example.org", &foreign);
    foreign.as_object_mut().unwrap().remove("meta");
    let records = json!([
        { "name": "WWW.example.org.", "type": "CNAME", "content": "Example.net." },
        text("v=spf1 -all"), quoted, srv("SIP.example.org."), caas[0], caas[1], mx(20), foreign,
    ]);
    let run = Run::new("cloudflare", json!({ "zones": { "example.org": { "records": records } } }));
    let new = r#"+ record/example.org TXT "say \" ""#;
    assert_eq!(run.deploy(&server).await, [&format!("+ record/{MARK}"), new]);
    server.insert_record("example.org", &mx(10));
    assert_eq!(run.deploy(&server).await, ["- record/example.org MX 10 mx.example.net"]);

    // Two records exchange their priorities.
    let mut other = mx(10);
    other["content"] = "mx.example.com".into();
    let mut two = run.clone();
    let records = &mut two.resources["zones"]["example.org"]["records"];
    records.as_array_mut().unwrap().push(other);
    two.deploy(&server).await;
    let records = &mut two.resources["zones"]["example.org"]["records"];
    (records[6]["priority"], records[8]["priority"]) = (10.into(), 20.into());
    let lines = [
        "~ record/example.org MX 20 mx.example.net  priority 20 -> 10",
        "~ record/example.org MX 10 mx.example.com  priority 10 -> 20",
    ];
    assert_eq!(two.deploy(&server).await, lines);
    run.deploy(&server).await;

    // A value changes. What is not declared remains as it is.
    let mut run = run;
    let mut www = json!({ "name": "www.example.org", "type": "CNAME", "content": "example.com" });
    run.resources["zones"]["example.org"]["records"][0] = www.clone();
    let line =
        r#"~ record/www.example.org CNAME example.net  content "example.net" -> "example.com""#;
    assert_eq!(run.deploy(&server).await, [line]);
    let record = server.records().into_iter().find(|it| it["type"] == "CNAME").unwrap();
    assert_eq!([&record["ttl"], &record["proxied"]], [&json!(60), &json!(true)]);
    (www["content"], www["proxied"]) = ("example.net".into(), false.into());
    run.resources["zones"]["example.org"]["records"][0] = www.clone();
    let line = "~ record/www.example.org CNAME example.com  \
        content \"example.com\" -> \"example.net\", proxied true -> false";
    assert_eq!(run.deploy(&server).await, [line]);

    www["content"] = "example.com".into();
    for (name, error) in [
        ("www", "`www CNAME example.com` is not in its zone, or in none that is declared"),
        ("www.example.net", "`www.example.net CNAME example.com` is not in its zone, or in none"),
        ("b\u{fc}cher.example.org", "has a name that is not in ASCII"),
    ] {
        www["name"] = name.into();
        run.resources["zones"]["example.org"]["records"][0] = www.clone();
        assert!(run.error(&server).await.contains(error));
    }
}

// r[provider.atomic]
#[tokio::test(start_paused = true)]
async fn a_change_that_is_refused_leaves_all_records() {
    let server = Server::default();
    server.zone("example.org", &[]);
    let old = json!([a("a.example.org", "203.0.113.1"), a("b.example.org", "203.0.113.1")]);
    Run::new("cloudflare", zone(&old)).deploy(&server).await;
    let before = server.records();
    let alias = json!({ "name": "b.example.org", "type": "CNAME", "content": "example.net" });
    let mut new = [
        a("a.example.org", "203.0.113.2"),
        alias,
        json!({ "name": "c.example.org", "type": "NONE" }),
    ];
    let refused = Run::new("cloudflare", zone(&json!(new)));
    let error = refused.run(&server, false).await.1.unwrap_err();
    assert!(format!("{error:#}").contains("status 400"), "{error:#}");
    assert_eq!(server.records(), before);

    new[2]["type"] = "TXT".into();
    new[2]["content"] = "text".into();
    Run::new("cloudflare", zone(&json!(new))).deploy(&server).await;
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

    // A set of records with the same name and type is declared as a whole.
    let text = |content: &str| json!({ "name": "example.org", "type": "TXT", "content": content });
    let verified = Server::default();
    verified.zone("example.org", &[text("verification")]);
    let error = Run::new("cloudflare", zone(&json!([text("v=spf1 -all")]))).error(&verified).await;
    let expected = "`record/example.org TXT \"verification\"` is not declared, so \
        `record/example.org TXT \"v=spf1 -all\"` is not made: declare both, or run \
        `locket deploy --delete 'record/example.org TXT \"verification\"'`";
    assert_eq!(error, expected);

    // The NS records of a delegated name exclude others, and those of the zone do not.
    let ns = |name| json!({ "name": name, "type": "NS", "content": "ns.example.net" });
    let delegated = Server::default();
    delegated.zone("example.org", &[ns("example.org"), ns("lab.example.org")]);
    let names = ["example.org", "lab.example.org"].map(|name| a(name, "203.0.113.1"));
    let declared = Run::new("cloudflare", zone(&json!(names)));
    let error = declared.error(&delegated).await;
    assert!(error.contains("`record/lab.example.org NS ns.example.net` is not"), "{error}");
    assert!(!error.contains("`record/example.org NS"), "{error}");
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
    let error = "another product of Cloudflare has `record/mail.example.org A 203.0.113.2`, which \
        excludes `record/mail.example.org CNAME example.net`";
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
    assert_eq!(run.deploy_briefly(&server).await, lines);

    // An archived repository changes only if it no longer is.
    run.resources["repositories"]["alice/old"]["archived"] = true.into();
    assert_eq!(run.deploy(&server).await, ["~ repository/alice/old  archived false -> true"]);
    run.resources["repositories"]["alice/old"] = json!({ "has_wiki": false });
    let error = "`repository/alice/old` is archived, so its settings can't change: declare \
        `archived = false`";
    assert_eq!(run.error(&server).await, error);
    run.resources["repositories"]["alice/old"]["archived"] = false.into();
    let line = "~ repository/alice/old  archived true -> false, has_wiki true -> false";
    assert_eq!(run.deploy(&server).await, [line]);

    run.resources["repositories"].as_object_mut().unwrap().remove("lab/notes");
    assert_eq!(run.deploy(&server).await, ["! repository/lab/notes  is not declared"]);
    let lines = run.delete("repository/lab/notes").deploy(&server).await;
    assert_eq!(lines, ["- repository/lab/notes"]);
}

// r[provider.repeat]
#[tokio::test(start_paused = true)]
async fn what_is_not_declared_does_not_change() {
    let server = Server::default();
    server.organization("lab", &["alice"]);
    let notes = json!({ "full_name": "alice/notes", "private": false, "archived": false,
        "has_wiki": true, "description": "Old" });
    server.insert("repos/alice/notes", notes.clone());
    let resources = json!({ "organizations": { "lab": { "members": { "alice": "admin" } } },
        "repositories": { "alice/notes": {} } });
    let mut run = Run::new("github", resources);
    assert_eq!(run.deploy(&server).await, [""; 0]);
    run.resources["repositories"] =
        json!({ "alice/new": {}, "alice/notes": { "description": "New" } });
    let lines = [
        "+ repository/alice/new  private true",
        r#"~ repository/alice/notes  description "Old" -> "New""#,
    ];
    assert_eq!(run.deploy(&server).await, lines);
    assert_eq!(server.get("repos/alice/new")["private"], true);
    let mut new = notes;
    new["description"] = "New".into();
    assert_eq!(server.get("repos/alice/notes"), new);
    // The list has these fields, and lacks the next one.
    server.asked();
    run.run(&server, true).await.1.unwrap();
    assert!(server.asked().iter().all(|path| !path.starts_with("repos/")));
    run.resources["repositories"]["alice/notes"]["allow_squash_merge"] = false.into();
    let line = "~ repository/alice/notes  allow_squash_merge null -> false";
    assert_eq!(run.deploy(&server).await, [line]);

    // Neither the settings, the rules nor `proxied` are declared.
    let server = Server::default();
    let www = json!({ "name": "www.example.org", "type": "A", "content": "203.0.113.1", "ttl": 1,
        "proxied": true });
    server.zone("example.org", &[www]);
    let www = json!({ "name": "www.example.org", "type": "A", "content": "203.0.113.1" });
    let mut run =
        Run::new("cloudflare", json!({ "zones": { "example.org": { "records": [www] } } }));
    assert_eq!(run.deploy(&server).await, [format!("+ record/{MARK}")]);

    // A rule that is not enabled, beside another one that changes.
    let rule = |expression: &str| json!({ "action": "block", "expression": expression });
    let phase = "http_request_firewall_custom";
    let mut declare = async |rules: Value| {
        run.resources["zones"]["example.org"]["rules"] = json!({ phase: rules });
        run.deploy(&server).await
    };
    declare(json!([rule("a"), rule("b")])).await;
    let path = format!("client/v4/zones/example.org/rulesets/{phase}");
    let mut ruleset = server.get(&path);
    (ruleset["description"], ruleset["rules"][0]["enabled"]) = ("Mine".into(), false.into());
    ruleset["rules"][0]["action_parameters"] =
        json!({ "id": "waf", "overrides": { "rules": [{ "id": "1", "enabled": false }] } });
    server.insert(&path, ruleset);
    assert_eq!(declare(json!([rule("a"), rule("b")])).await, [""; 0]);
    let mut stricter = rule("a");
    stricter["action_parameters"] =
        json!({ "id": "other", "overrides": { "rules": [{ "id": "1", "action": "log" }] } });
    declare(json!([rule("c"), stricter])).await;
    let ruleset = server.get(&path);
    let enabled = [&ruleset["rules"][0]["enabled"], &ruleset["rules"][1]["enabled"]];
    assert_eq!(enabled, [true, false]);
    let overrides = json!({ "rules": [{ "id": "1", "enabled": false, "action": "log" }] });
    assert_eq!(ruleset["rules"][1]["action_parameters"]["overrides"], overrides);
    assert_eq!(ruleset["description"], "Mine");

    // The firewall and the snapshots of a machine.
    let server = Server::default();
    let mut resources = project("us-central1-a", "small", 20, &["server"]);
    Run::new("google-cloud", resources.clone()).deploy(&server).await;
    resources["machines"]["server"] = json!({ "type": "small", "disk": 20 });
    resources["buckets"]["log"]["location"] = "EU".into();
    assert_eq!(Run::new("google-cloud", resources.clone()).deploy(&server).await, [""; 0]);
    // A new machine has every port open, and no snapshots. The rule is that of another release.
    let path = "compute/v1/projects/example/global/firewalls/locket";
    server.insert(
        path,
        json!({ "name": "locket", "targetTags": ["locket"],
        "selfLink": format!("https://www.googleapis.com/{path}") }),
    );
    resources["machines"]["web"] = json!({ "type": "small", "disk": 20 });
    let old = "! firewall/locket  is not declared";
    let lines = Run::new("google-cloud", resources).deploy(&server).await;
    assert_eq!(lines[0], r#"+ firewall/web  allowed [{"IPProtocol":"all"}], targetTags ["web"]"#);
    assert!(lines[2].contains(r#""natIP":"address/web""#), "{}", lines[2]);
    assert_eq!([&*lines[1], &*lines[3]], ["+ address/web", old]);
}

// r[provider.first]
#[tokio::test(start_paused = true)]
async fn everything_is_checked_before_the_first_change() {
    let server = Server::default();
    server.organization("lab", &["alice", "bob"]);
    let old = json!({ "full_name": "alice/old", "private": false, "archived": true });
    server.insert("repos/alice/old", old.clone());
    server.insert("repos/alice/first", old);
    server.rename("first", "second");
    let lab =
        json!({ "settings": { "blog": "https://example.org" }, "members": { "alice": "admin" } });
    for (repository, error) in [
        ("alice/old", "`repository/alice/old` is archived"),
        ("alice/first", "`repository/alice/first` has now the name `alice/second`"),
        ("carol/notes", "`carol` is neither in `organizations` nor the user of the token"),
    ] {
        let resources = json!({ "organizations": { "lab": lab.clone() },
            "repositories": { "alice/new": {}, repository: { "private": true } } });
        let found = Run::new("github", resources).error(&server).await;
        assert!(found.starts_with(error), "{found}");
    }

    // The second zone has a conflict.
    let server = Server::default();
    let alias = json!({ "name": "www.example.org", "type": "CNAME", "content": "example.net" });
    server.zone("example.org", &[alias]);
    server.zone("example.com", &[]);
    server.zone("example.net", &[]);
    let zones = json!({ "zones": { "example.com": { "settings": { "ssl": "strict" } },
        "example.org": { "records": [a("www.example.org", "203.0.113.1")] } } });
    let run = Run::new("cloudflare", zones);
    assert!(run.error(&server).await.contains("is not declared, so `record/www.example.org A"));
}

// r[provider.diff]
#[tokio::test(start_paused = true)]
async fn the_lines_before_an_error_are_printed() {
    let server = Server::default();
    server.silence("/addresses/server");
    let run = Run::new("google-cloud", project("us-central1-a", "small", 20, &["server"]));
    let start = Instant::now();
    let (lines, result) = run.run(&server, true).await;
    assert_eq!(result.unwrap_err().root_cause().to_string(), "the vendor does not answer");
    assert_eq!(lines.last().unwrap(), "+ address/server");
    assert!((PATIENCE..2 * PATIENCE).contains(&start.elapsed()));
}

// r[provider.unreachable]
#[tokio::test(start_paused = true)]
async fn a_vendor_that_never_answers_ends_its_provider_sooner() {
    let run = Run::new("github", json!({ "repositories": { "alice/notes": {} } }));
    let server = Server::default();
    server.silence("");
    let start = Instant::now();
    let (_, result) = run.run(&server, false).await;
    assert_eq!(result.unwrap_err().root_cause().to_string(), "the vendor does not answer");
    assert!(start.elapsed() < UNREACHABLE + Duration::from_secs(1));
}

#[tokio::test(start_paused = true)]
async fn a_provider_waits_for_a_vendor_that_limits_its_first_request() {
    let run = Run::new("github", json!({ "repositories": { "alice/notes": {} } }));
    let server = Server::default();
    // GitHub asks for a pause of at least a minute.
    server.limit(Duration::from_secs(61));
    assert_eq!(run.deploy_briefly(&server).await, ["+ repository/alice/notes"]);
}

// r[provider.address]
#[tokio::test(start_paused = true)]
async fn a_zone_is_read_when_the_records_are_known() {
    let server = Server::default();
    server.zone("example.org", &[]);
    let run = Run::new("cloudflare", json!({ "zones": { "example.org": {} } }));
    let provider = run.provider(&server, false);
    assert_eq!(provider.run(Some(&[]), None).await.unwrap(), [""; 0]);
    // The hosts switch, and somebody else makes the record.
    let record = a("www.example.org", "203.0.113.1");
    server.insert_record("example.org", &record);
    let lines = provider.run(Some(&[]), Some(&json!([record]).to_string())).await.unwrap();
    assert_eq!(lines, [format!("+ record/{MARK}")]);
}

// r[provider.renamed]
#[tokio::test(start_paused = true)]
async fn a_repository_is_found_by_any_spelling() {
    let server = Server::default();
    let run = |name: &str| Run::new("github", json!({ "repositories": { name: {} } }));
    assert_eq!(run("Alice/Notes").deploy_briefly(&server).await, ["+ repository/alice/notes"]);
    assert_eq!(server.get("repos/alice/notes")["full_name"], "alice/Notes");
    assert_eq!(run("alice/notes").deploy(&server).await, [""; 0]);

    server.rename("notes", "Diary");
    let error = "`repository/alice/notes` has now the name `alice/Diary`: declare it so";
    assert_eq!(run("alice/notes").error(&server).await, error);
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
        "+ access/log",
        "+ firewall/server",
        "+ schedule/server",
        "+ address/server",
        "+ machine/server",
    ];
    assert_eq!(run.deploy_briefly(&server).await, lines);
    let machine = server.get("zones/us-central1-a/instances/server");
    assert_eq!(machine["metadata"]["items"][0]["value"], CREDENTIAL);
    let disk = server.get("zones/us-central1-a/disks/server");
    assert_eq!(machine["networkInterfaces"][0]["accessConfigs"][0]["natIP"], "203.0.113.7");
    assert!(disk["resourcePolicies"][0].as_str().unwrap().ends_with("/resourcePolicies/server"));

    // The policy names the account, and the machine is there.
    server.asked();
    run.run(&server, true).await.1.unwrap();
    let is_needless = |path: &String| path.contains("/serviceAccounts/") || path.ends_with("/o");
    assert!(!server.asked().iter().any(is_needless));
    let policy = "storage/v1/b/log/iam";
    let account = "serviceAccount:locket@example.iam.gserviceaccount.com";
    assert_eq!(server.get(policy)["bindings"][0]["members"], json!([account]));
    server.remove(&format!("v1/projects/example/serviceAccounts/{}", &account[15..]));
    let bindings = json!([{ "role": "roles/storage.objectUser",
        "members": [format!("deleted:{account}?uid=1")] }]);
    server.insert(policy, json!({ "etag": "CAE=", "bindings": bindings }));
    assert_eq!(run.deploy_briefly(&server).await, ["+ service-account/locket", "+ access/log"]);

    let mut larger = project(zone, "small", 30, &["server"]);
    larger["machines"]["server"]["snapshots"] = 0.into();
    larger["machines"]["server"]["allowed"] = json!([]);
    let lines = [
        r#"~ disk/server  sizeGb "20" -> "30""#,
        "~ disk/server  snapshots off",
        "- firewall/server",
        "- schedule/server",
    ];
    // A machine that declares to have no rule and no snapshots.
    assert_eq!(Run::new("google-cloud", larger).deploy(&server).await, lines);
    let mut again = run.clone();
    again.resources["machines"]["server"]["disk"] = 30.into();
    again.deploy(&server).await;
    let error = "`disk/server` has 30 GiB, and a disk can't become smaller than it is";
    assert_eq!(run.error(&server).await, error);

    let none = Run::new("google-cloud", project(zone, "small", 20, &[]));
    let kept = |kind: &str| format!("! {kind}/server  is not declared");
    let all = ["machine", "disk", "address", "firewall", "schedule"].map(kept);
    assert_eq!(none.deploy(&server).await[..5], all);
    let lines = none.delete("machine/server").deploy(&server).await;
    let address = "! address/server  has no machine: Locket makes one again for this name";
    let after = ["- machine/server", &all[1], &all[2], address, &all[3], &all[4]];
    assert_eq!(lines[..6], after);
    assert_eq!(server.get("zones/us-central1-a/disks/server")["sizeGb"], "30");
    // The schedule is in use as long as the disk is there.
    let mut none = none;
    let rest = ["disk/server", "address/server", "firewall/server", "schedule/server"];
    none.deletes = rest.map(str::to_owned).into();
    assert_eq!(none.deploy(&server).await, rest.map(|id| format!("- {id}")));
}

// r[provider.first]
#[tokio::test(start_paused = true)]
async fn all_machines_are_checked_before_one_changes() {
    let (server, zone) = (Server::default(), "us-central1-a");
    let old = project(zone, "small", 20, &["server", "web"]);
    Run::new("google-cloud", old.clone()).deploy(&server).await;
    let mut new = old;
    new["machines"]["server"]["disk"] = 30.into();
    new["machines"]["server"]["allowed"] = json!([]);
    new["buckets"] = json!({ "photos": {} });
    let before = server.state();
    for (field, value, error) in [
        ("type", json!("large"), "/small`: declare it so, or change it"),
        ("disk", json!(10), "a disk can't become smaller than it is"),
        ("name", json!("other"), "`web` has a machine elsewhere: declare none in this project"),
    ] {
        let mut wrong = Run::new("google-cloud", new.clone());
        wrong.resources["machines"]["web"][field] = value;
        wrong.hosts = vec!["web".to_owned()];
        server.insert("storage/v1/b/log/o/manifest", json!({}));
        assert!(wrong.error(&server).await.ends_with(error));
        server.remove("storage/v1/b/log/o/manifest");
        assert_eq!(server.state(), before);
    }
}

// r[provider.complete]
#[tokio::test(start_paused = true)]
async fn nothing_changes_while_a_place_does_not_answer() {
    let (server, zone) = (Server::default(), "us-central1-a");
    Run::new("google-cloud", project(zone, "small", 20, &["server"])).deploy(&server).await;
    let before = server.state();
    let none = Run::new("google-cloud", project(zone, "small", 20, &[]));
    for place in [zone, "us-central1"] {
        server.hide(Some(place));
        let error = none.error(&server).await;
        assert!(error.contains("the list is not complete"), "{error}");
        assert_eq!(server.state(), before);
    }
}

// r[provider.first]
#[tokio::test(start_paused = true)]
async fn the_machine_of_the_log_host_does_not_need_the_log() {
    let (server, zone) = (Server::default(), "us-central1-a");
    let mut resources = project(zone, "small", 20, &["server", "web"]);
    resources["buckets"] = json!({ "photos": {} });
    let provider = Run::new("google-cloud", resources.clone()).provider(&server, false);
    let lines = provider.run(None, None).await.unwrap();
    assert!(lines.last().unwrap().starts_with("+ machine/server "));
    let lines = provider.run(Some(&[]), None).await.unwrap();
    assert_eq!(lines[0], "+ bucket/photos");
    assert!(lines.last().unwrap().starts_with("+ machine/web "));

    // The machine exists, so nothing changes before the log answers.
    resources["machines"]["server"]["disk"] = 30.into();
    let before = server.state();
    let provider = Run::new("google-cloud", resources).provider(&server, false);
    assert_eq!(provider.run(None, None).await.unwrap(), [""; 0]);
    assert_eq!(server.state(), before);
}

// r[provider.data] r[provider.repeat]
#[tokio::test(start_paused = true)]
async fn a_machine_can_have_another_name_than_its_host() {
    let (server, zone) = (Server::default(), "us-central1-a");
    let none = Run::new("google-cloud", project(zone, "small", 20, &[]));
    assert_eq!(none.deploy_briefly(&server).await, ["+ bucket/log"]);
    let mut resources = project(zone, "small", 20, &["server"]);
    resources["machines"]["server"]["name"] = "lab-server".into();
    let mut run = Run::new("google-cloud", resources);
    assert!(run.deploy_briefly(&server).await.contains(&"+ machine/lab-server".to_owned()));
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
    let provider = Run::new("google-cloud", resources).provider(&server, false);
    let (log, app) = provider.load(false).await.unwrap();
    let resources = provider.described.resources.to_string();
    let hosts = Some(Vec::new());
    let declared =
        locket_provider::Declared { resources, deletes: Vec::new(), hosts, records: None };
    let mut batch = Batch::after(log.read(&[], None).await.position);
    batch.publish("google-cloud", Some(&declared));
    let mut after = log.append(batch).await.unwrap();
    let ended = async {
        loop {
            let page = log.read(&[Provided::key("google-cloud")], Some(after)).await;
            after = page.position;
            let mut states = page.events.iter().map(|it| it.decode::<Provided>().unwrap());
            if let Some(it) = states.find_map(|it| it.filter(|it| it.has_ended)) {
                break it.error;
            }
        }
    };
    let error = select! {
        error = ended => error,
        () = app.run() => panic!("the app has ended"),
    };
    assert_eq!(error, None);
    let is_free = |text: &[u8]| {
        let has = |secret: &str| text.windows(secret.len()).any(|it| it == secret.as_bytes());
        !has(TOKEN) && !has(CREDENTIAL)
    };
    let mut bodies = 0;
    for event in log.read(&[Key::ALL], Some(0.into())).await.events {
        let Some(value) = event.value else { continue };
        assert!(is_free(value.bytes()));
        for digest in value.blobs() {
            let blob = load_into(&log, *digest, || Ok(Vec::new())).await;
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
    assert!(web.deploy_briefly(&server).await.contains(&"+ machine/web".to_owned()));

    // A machine that the user has deleted is made again, with its disk.
    web.hosts = vec!["web".to_owned()];
    let large = Run { resources: project(zone, "large", 20, &["web"]), ..web.clone() };
    assert!(large.error(&server).await.ends_with("/small`: declare it so, or change it"));
    server.delete_machine("web");
    let elsewhere = project("europe-west1-b", "small", 20, &["web"]);
    let elsewhere = Run { resources: elsewhere, ..web.clone() };
    assert!(elsewhere.run(&server, false).await.1.is_err());
    assert_eq!(server.get("zones/europe-west1-b/instances/web"), Value::Null);
    assert!(large.run(&server, false).await.0.iter().any(|it| it.starts_with("+ machine/web ")));
}

// r[provider.address]
#[tokio::test]
async fn records_need_the_address_of_every_public_host() {
    let store = Store::open(storage("memory:///", None).unwrap()).await.unwrap();
    let log = store.log(Author::Locket);
    let publish = async |host: &str, ipv4: Option<&str>| {
        let mut batch = Batch::after(log.read(&[], None).await.position);
        let ipv6 = Some("2001:db8::7".to_owned());
        batch.publish(host, Some(&Address { ipv4: ipv4.map(str::to_owned), ipv6 }));
        log.append(batch).await.unwrap();
    };
    let route = |(address, target): (&str, _)| {
        (address.to_owned(), Route { hosts: ["server".parse().unwrap()].into(), target })
    };
    let addresses = [
        ("example.org", Target::Port(8080)),
        ("example.org/charts", Target::Port(8080)),
        ("mail.example.org", Target::Port(8080)),
        // Cloudflare would end TLS for it.
        ("mx.example.org", Target::Tls(8443)),
        ("a.localhost", Target::Port(8080)),
    ];
    let public = ["server", "spare"].map(|host| host.parse().unwrap()).into();
    let next = Declared { routes: addresses.map(route).into(), public, ..Declared::default() };
    let modules = [
        json!({ "name": "mail.example.org" }),
        json!({ "name": "example.org", "type": "MX", "content": "mail.example.org" }),
    ];
    // One that is no longer public does not count.
    publish("former", Some("203.0.113.9")).await;
    publish("server", Some("203.0.113.7")).await;
    assert_eq!(records(&log, &next, &modules).await.1, ["spare".parse().unwrap()]);
    publish("spare", None).await;
    assert_eq!(records(&log, &next, &modules).await.1, ["spare".parse().unwrap()]);

    publish("spare", Some("203.0.113.8")).await;
    let (records, unknown) = records(&log, &next, &modules).await;
    assert_eq!(unknown, []);
    let proxied = records.iter().filter(|it| it["proxied"] == true).map(line);
    let proxied: BTreeSet<_> = proxied.collect();
    let expected = ["A 203.0.113.7", "A 203.0.113.8", "AAAA 2001:db8::7"];
    assert_eq!(proxied, expected.map(|it| format!("example.org {it}")).into());
    assert_eq!(records.len(), 13);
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
                    json!({ "private": random.random::<bool>(), "has_wiki": wiki,
                        "archived": false }),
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

/// Returns the resources without what a configuration of [`random_run`] does not declare.
fn declared_state(server: &Server) -> BTreeMap<String, Value> {
    let resources = server.state().into_iter().map(|(mut path, mut resource)| {
        if let Some((zone, _)) = path.split_once("/dns_records/") {
            path = format!("{zone} {} {}", resource["name"], resource["content"]);
            resource["id"] = Value::Null;
        }
        if let Some(fields) = resource.as_object_mut() {
            fields.remove("description");
        }
        (path, resource)
    });
    resources.collect()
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

    let kept = lines.iter().filter_map(|line| line.strip_prefix("! ")?.split("  ").next());
    new.deletes.extend(kept.map(str::to_owned));
    new.deploy(&server).await;
    // A machine that is gone no longer uses its firewall rule.
    let lines = new.deploy(&server).await;
    assert!(lines.is_empty(), "{lines:#?}");
    let other = empty();
    new.deploy(&other).await;
    let (state, expected) = (declared_state(&server), declared_state(&other));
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
