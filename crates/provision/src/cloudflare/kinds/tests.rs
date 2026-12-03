//! Cloudflare's kinds against its API served on loopback, and its accounts through the engine.

use std::cell::RefCell;

use expect_test::expect;
use secrecy::SecretString;
use serde_json::{Value as Json, json};
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{
    Access, Cloudflare, Declaration, File, Marked, Opened, Required, Scope, bot_management, bucket,
    record, setting,
};
use crate::cloudflare::{Client, Record, r2};
use crate::engine::{
    Accounts, Address, Context, Held, Kind, Known, Observed, Refused, observe, plan, render,
};
use crate::fixtures::answer;
use crate::http::Failure;

thread_local! {
    /// The address of the API a test serves, which [`Cloudflare::open`] reaches.
    pub(super) static API: RefCell<Option<String>> = const { RefCell::new(None) };
}

const TOKEN: &str = "cloudflare-test-token";
const ACCOUNT: &str = "0123456789abcdef0123456789abcdef";

fn token() -> SecretString {
    SecretString::from(TOKEN)
}

fn api(server: &MockServer) -> String {
    format!("{}/", server.uri())
}

fn scope(settings: &[&str], bot_management: bool) -> Scope {
    Scope {
        settings: settings.iter().map(|id| (*id).to_owned()).collect(),
        bot_management,
    }
}

/// A zone's access, reading the records the locket `own` marks.
fn zone_access(server: &MockServer, scope: Scope) -> Access {
    let client = Client::at("012.dev", token(), &api(server)).owned_by(Some("own"));
    Access(Opened::Zone { client, scope })
}

fn account_access(server: &MockServer, jurisdictions: &[r2::Jurisdiction]) -> Access {
    let jurisdictions = jurisdictions.iter().copied().collect();
    Access(Opened::Account(r2::Client::listing(
        ACCOUNT,
        jurisdictions,
        token(),
        &api(server),
    )))
}

async fn zone(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/zones"))
        .and(query_param("name", "012.dev"))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(answer(json!([{ "id": "z1", "name": "012.dev" }])))
        .mount(server)
        .await;
}

fn page(result: Json) -> ResponseTemplate {
    let count = result.as_array().map_or(0, Vec::len);
    ResponseTemplate::new(200).set_body_json(json!({
        "success": true, "errors": [], "messages": [], "result": result,
        "result_info": { "page": 1, "per_page": 100, "count": count, "total_count": count,
                         "total_pages": 1 },
    }))
}

/// Writes held objects one to a line: key, id and state.
fn shown<K: Kind>(held: &[Held<K>]) -> String
where
    K::State: serde::Serialize,
{
    held.iter()
        .map(|held| {
            let state = serde_json::to_string(&held.state).expect("a state");
            format!("{} #{} {state}\n", held.key, held.id)
        })
        .collect()
}

fn dns(r#type: &str, name: &str, content: &str) -> Json {
    json!({ "id": format!("{}-{name}", r#type.to_lowercase()), "type": r#type, "name": name,
            "content": content, "ttl": 1, "proxied": false })
}

fn state(content: &str) -> record::State {
    record::State {
        content: content.to_owned(),
        ttl: 1,
        proxied: false,
        priority: None,
        comment: Some(String::from("locket own web")),
    }
}

// A record is read in its normal form: its name in full, a host name, TXT text and AAAA address
// as they compare, and its mark kept only where the comment is one. A record another locket
// marks is not listed.
#[tokio::test]
async fn records_list_in_their_normal_form() {
    let server = MockServer::start().await;
    zone(&server).await;
    let marked = |mut record: Json, comment: &str| {
        record["comment"] = json!(comment);
        record
    };
    let mut mx = dns("MX", "012.dev", "Mail.012.dev.");
    mx["priority"] = json!(10);
    Mock::given(method("GET"))
        .and(path("/zones/z1/dns_records"))
        .respond_with(page(json!([
            marked(dns("A", "www", "192.0.2.1"), "locket own web"),
            marked(
                dns("CNAME", "Alias.012.dev.", "Target.Example.NET."),
                "hello"
            ),
            dns("TXT", "012.dev", r#""v=spf1 " "-all""#),
            dns("AAAA", "v6.012.dev", "2001:0db8:0:0:0:0:0:1"),
            mx,
            marked(dns("A", "other.012.dev", "192.0.2.9"), "locket other web"),
        ])))
        .mount(&server)
        .await;
    let access = zone_access(&server, scope(&[], false));
    let listing = record::Kind::list(&access).await.expect("listed");
    expect![[r#"
        A/www.012.dev 192.0.2.1 #a-www {"content":"192.0.2.1","ttl":1,"proxied":false,"priority":null,"comment":"locket own web"}
        CNAME/alias.012.dev #cname-Alias.012.dev. {"content":"target.example.net","ttl":1,"proxied":false,"priority":null,"comment":null}
        TXT/012.dev v=spf1 -all #txt-012.dev {"content":"v=spf1 -all","ttl":1,"proxied":false,"priority":null,"comment":null}
        AAAA/v6.012.dev 2001:db8::1 #aaaa-v6.012.dev {"content":"2001:db8::1","ttl":1,"proxied":false,"priority":null,"comment":null}
        MX/012.dev mail.012.dev #mx-012.dev {"content":"mail.012.dev","ttl":1,"proxied":false,"priority":10,"comment":null}
    "#]]
    .assert_eq(&shown(&listing.held));
}

#[tokio::test]
async fn a_record_is_created_overwritten_and_deleted() {
    let server = MockServer::start().await;
    zone(&server).await;
    let created = json!({
        "id": "r1", "type": "A", "name": "www.012.dev", "content": "192.0.2.1", "ttl": 1,
        "proxied": false, "comment": "locket own web",
    });
    Mock::given(method("POST"))
        .and(path("/zones/z1/dns_records"))
        .and(body_json(json!({
            "type": "A", "name": "www.012.dev", "content": "192.0.2.1", "ttl": 1,
            "proxied": false, "comment": "locket own web",
        })))
        .respond_with(answer(created.clone()))
        .expect(1)
        .mount(&server)
        .await;
    let access = zone_access(&server, scope(&[], false));
    let key = record::Key::of("A", "www.012.dev", "192.0.2.1");
    let held = record::Kind::create(&access, &key, &state("192.0.2.1"))
        .await
        .expect("created");
    assert_eq!(held.id, "r1");

    // An update keeps what the held record carries and lays the state over it.
    let mut current = created.clone();
    current["tags"] = json!(["a:b"]);
    current["zone_id"] = json!("z1");
    Mock::given(method("GET"))
        .and(path("/zones/z1/dns_records/r1"))
        .respond_with(answer(current))
        .expect(1)
        .mount(&server)
        .await;
    let mut changed = created.clone();
    changed["ttl"] = json!(300);
    Mock::given(method("PUT"))
        .and(path("/zones/z1/dns_records/r1"))
        .and(body_json(json!({
            "type": "A", "name": "www.012.dev", "content": "192.0.2.1", "ttl": 300,
            "proxied": false, "comment": "locket own web", "tags": ["a:b"],
        })))
        .respond_with(answer(changed))
        .expect(1)
        .mount(&server)
        .await;
    let desired = record::State {
        ttl: 300,
        ..state("192.0.2.1")
    };
    let updated = record::Kind::update(&access, &held, &desired)
        .await
        .expect("updated");
    assert_eq!(updated.state, desired);

    Mock::given(method("DELETE"))
        .and(path("/zones/z1/dns_records/r1"))
        .respond_with(answer(json!({ "id": "r1" })))
        .expect(1)
        .mount(&server)
        .await;
    record::Kind::delete(&access, &held).await.expect("deleted");
}

// A write after which the zone holds another value is a failure that says Cloudflare kept it.
#[tokio::test]
async fn a_record_whose_write_is_not_kept_fails() {
    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("POST"))
        .and(path("/zones/z1/dns_records"))
        .respond_with(answer(dns("A", "www.012.dev", "192.0.2.2")))
        .mount(&server)
        .await;
    let access = zone_access(&server, scope(&[], false));
    let key = record::Key::of("A", "www.012.dev", "192.0.2.1");
    let failed = record::Kind::create(&access, &key, &state("192.0.2.1")).await;
    assert!(matches!(failed, Err(Failure::Kept(_))), "{failed:?}");
}

#[test]
fn record_content_is_normalised_by_type() {
    for (r#type, raw, normal) in [
        ("CNAME", "Target.Example.NET.", "target.example.net"),
        ("MX", "mail.bücher.example", "mail.xn--bcher-kva.example"),
        ("NS", "NS1.Example.net", "ns1.example.net"),
        ("PTR", ".", "."),
        (
            "TXT",
            r#""v=spf1 " "include:x -all""#,
            "v=spf1 include:x -all",
        ),
        ("TXT", r#""a\"b""#, "a\"b"),
        ("TXT", "plain", "plain"),
        ("TXT", r#""open"#, r#""open"#),
        ("AAAA", "2001:0DB8:0:0::1", "2001:db8::1"),
        ("AAAA", "not an address", "not an address"),
        ("A", "192.0.2.1", "192.0.2.1"),
        (
            "CAA",
            r#"0 issue "Example.net""#,
            r#"0 issue "Example.net""#,
        ),
    ] {
        assert_eq!(record::content(r#type, raw), normal, "{type} {raw}");
    }
}

#[test]
fn a_cname_is_the_one_record_of_its_name_and_other_types_are_keyed_by_content() {
    let cname = record::Key::of("CNAME", "a.012.dev", "x.example");
    assert_eq!(cname, record::Key::of("CNAME", "a.012.dev", "y.example"));
    assert_eq!(cname.to_string(), "CNAME/a.012.dev");
    let txt = record::Key::of("TXT", "a.012.dev", "text");
    assert_ne!(txt, record::Key::of("TXT", "a.012.dev", "other"));
    assert_eq!(txt.to_string(), "TXT/a.012.dev text");
}

fn stated(r#type: &str, name: &str, content: &str) -> Record {
    serde_json::from_value::<RecordFile>(
        json!({ "type": r#type, "name": name, "content": content }),
    )
    .expect("a record")
    .0
}

/// A record as `locket.dns` states it, read through the old grammar.
#[derive(serde::Deserialize)]
#[serde(try_from = "crate::dns::Record")]
struct RecordFile(Record);

impl TryFrom<crate::dns::Record> for RecordFile {
    type Error = std::convert::Infallible;

    fn try_from(stated: crate::dns::Record) -> Result<Self, Self::Error> {
        let name = stated.name.clone().expect("a name");
        let crate::dns::Content::Text(content) = stated.content.clone() else {
            unreachable!("text content")
        };
        Ok(RecordFile(Record::stated(&stated, &name, content)))
    }
}

fn file(required: Required) -> File {
    File {
        required,
        ..File::default()
    }
}

fn derived_address(read: fn(&Observed) -> Result<Option<Vec<Record>>, Refused>) -> record::Derived {
    record::Derived {
        at: Address {
            provider: "google-cloud",
            account: String::from("acme"),
            kind: "address",
            key: String::from("mail"),
        },
        pending: vec![(String::from("A"), String::from("mail.012.dev"))],
        mark: String::from("locket own mail"),
        read,
    }
}

fn desired(file: &File) -> Result<Vec<(record::Key, Known<record::State>)>, Refused> {
    let observed = Observed::default();
    record::Kind::desired(&Context {
        account: "012.dev",
        file,
        observed: &observed,
    })
}

// A declared record is a state marked as its source's; one whose content waits on an address is
// after that address until it is held.
#[test]
fn a_derived_record_waits_for_its_address_and_is_stated_once_it_is_held() {
    let waiting = file(Required {
        records: vec![Marked {
            record: stated("TXT", "012.dev", r#""v=spf1 -all""#),
            mark: String::from("locket own web"),
        }],
        derived: vec![derived_address(|_| Ok(None))],
        ..Required::default()
    });
    let desired = desired(&waiting).expect("declared");
    assert_eq!(desired.len(), 2);
    assert_eq!(
        desired[0],
        (
            record::Key::of("TXT", "012.dev", "v=spf1 -all"),
            Known::Now(record::State {
                content: String::from("v=spf1 -all"),
                comment: Some(String::from("locket own web")),
                ..state("")
            })
        )
    );
    let (key, known) = &desired[1];
    assert_eq!(key.to_string(), "A/mail.012.dev");
    assert!(matches!(known, Known::After(at) if at.kind == "address" && at.key == "mail"));

    let held = file(Required {
        derived: vec![derived_address(|_| {
            Ok(Some(vec![stated("A", "mail.012.dev", "192.0.2.7")]))
        })],
        ..Required::default()
    });
    let desired = desired_of(&held);
    assert_eq!(
        desired,
        [(
            record::Key::of("A", "mail.012.dev", "192.0.2.7"),
            Known::Now(record::State {
                comment: Some(String::from("locket own mail")),
                ..state("192.0.2.7")
            })
        )]
    );
}

fn desired_of(file: &File) -> Vec<(record::Key, Known<record::State>)> {
    desired(file).expect("declared")
}

#[test]
fn a_record_cloudflare_refuses_and_a_misplaced_statement_are_refused_by_variant() {
    let proxied_txt = {
        let mut record = stated("TXT", "012.dev", "text");
        record.proxied = Some(true);
        record
    };
    let refused = desired(&file(Required {
        records: vec![Marked {
            record: proxied_txt,
            mark: String::from("locket own"),
        }],
        ..Required::default()
    }))
    .expect_err("refused");
    let declaration = refused
        .0
        .downcast_ref::<Declaration>()
        .expect("a declaration");
    assert!(matches!(declaration, Declaration::Record { zone, .. } if zone == "012.dev"));

    let in_zone = toml::from_str::<File>("[[records]]\ntype = \"A\"\n").expect("parses");
    let refused = desired(&in_zone).expect_err("refused");
    let declaration = refused
        .0
        .downcast_ref::<Declaration>()
        .expect("a declaration");
    assert!(matches!(
        declaration,
        Declaration::Misplaced {
            field: "records",
            ..
        }
    ));

    let bucket = toml::from_str::<File>("[buckets.abc]\n").expect("parses");
    let refused = desired(&bucket).expect_err("refused");
    let declaration = refused
        .0
        .downcast_ref::<Declaration>()
        .expect("a declaration");
    assert!(matches!(
        declaration,
        Declaration::Misplaced {
            field: "buckets",
            ..
        }
    ));
}

#[tokio::test]
async fn settings_list_the_declared_and_read_the_rest_by_id() {
    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/settings"))
        .respond_with(answer(json!([
            { "id": "ssl", "value": "strict", "editable": true },
            { "id": "brotli", "value": "on" },
        ])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/settings/always_use_https"))
        .respond_with(answer(json!({ "id": "always_use_https", "value": "off" })))
        .expect(1)
        .mount(&server)
        .await;
    let access = zone_access(&server, scope(&["always_use_https", "ssl"], false));
    let listing = setting::Kind::list(&access).await.expect("listed");
    expect![[r#"
        always_use_https #012.dev/always_use_https {"value":"off"}
        ssl #012.dev/ssl {"value":"strict"}
    "#]]
    .assert_eq(&shown(&{
        let mut held = listing.held;
        held.sort_by(|a, b| a.key.cmp(&b.key));
        held
    }));

    Mock::given(method("PATCH"))
        .and(path("/zones/z1/settings/ssl"))
        .and(body_json(json!({ "value": "full" })))
        .respond_with(answer(json!({ "id": "ssl", "value": "full" })))
        .expect(1)
        .mount(&server)
        .await;
    let desired = setting::State {
        value: json!("full"),
    };
    let held = Held {
        key: String::from("ssl"),
        id: String::from("012.dev/ssl"),
        state: setting::State {
            value: json!("strict"),
        },
    };
    let updated = setting::Kind::update(&access, &held, &desired)
        .await
        .expect("updated");
    assert_eq!(updated.state, desired);
}

// A zone's settings are stated by Cloudflare's id.
#[test]
fn declared_settings_are_stated_by_id() {
    let file = toml::from_str::<File>(
        r#"settings = { browser_cache_ttl = 30, security_header = { enabled = true } }"#,
    )
    .expect("a zone");
    let desired = desired_setting(&file);
    assert_eq!(
        desired
            .iter()
            .map(|(key, _)| key.as_str())
            .collect::<Vec<_>>(),
        ["browser_cache_ttl", "security_header"]
    );
}

fn desired_setting(file: &File) -> Vec<(String, Known<setting::State>)> {
    let observed = Observed::default();
    setting::Kind::desired(&Context {
        account: "012.dev",
        file,
        observed: &observed,
    })
    .expect("declared")
}

#[tokio::test]
async fn bot_management_puts_the_fields_that_change_alone() {
    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/bot_management"))
        .respond_with(answer(json!({
            "fight_mode": false, "ai_training": null, "ai_agents": { "muse": "block" },
        })))
        .expect(1)
        .mount(&server)
        .await;
    let access = zone_access(&server, scope(&[], true));
    let listing = bot_management::Kind::list(&access).await.expect("listed");
    expect![[r#"
        012.dev #z1 {"ai_agents":{"muse":"block"},"fight_mode":false}
    "#]]
    .assert_eq(&shown(&listing.held));

    Mock::given(method("PUT"))
        .and(path("/zones/z1/bot_management"))
        .and(body_json(json!({
            "ai_agents": { "muse": "block", "openai_agent": "block" },
        })))
        .respond_with(answer(json!({
            "fight_mode": false, "ai_agents": { "muse": "block", "openai_agent": "block" },
        })))
        .expect(1)
        .mount(&server)
        .await;
    let held = &listing.held[0];
    let mut desired = held.state.clone();
    desired.insert(
        String::from("ai_agents"),
        json!({ "muse": "block", "openai_agent": "block" }),
    );
    bot_management::Kind::update(&access, held, &desired)
        .await
        .expect("put");
}

// A declared field the zone does not hold agrees; one it holds is laid over by its declared
// members.
#[test]
fn bot_management_states_the_held_fields_with_the_declared_changes() {
    let file = toml::from_str::<File>(
        r#"bot-management = { fight_mode = true, ai_training = "block", ai_agents = { openai_agent = "block" } }"#,
    )
    .expect("a zone");
    let observed = Observed::default();
    let desired = bot_management::Kind::desired(&Context {
        account: "012.dev",
        file: &file,
        observed: &observed,
    })
    .expect("declared");
    let [(key, Known::Now(state))] = desired.as_slice() else {
        panic!("one object: {desired:?}");
    };
    assert_eq!(key, "012.dev");
    assert_eq!(state["ai_agents"], json!({ "openai_agent": "block" }));
    assert_eq!(state["fight_mode"], json!(true));
}

fn bucket_json(name: &str, location: &str, class: &str, jurisdiction: Option<&str>) -> Json {
    let mut bucket = json!({ "name": name, "location": location, "storage_class": class,
                             "creation_date": "2024-01-01T00:00:00Z" });
    if let Some(jurisdiction) = jurisdiction {
        bucket["jurisdiction"] = json!(jurisdiction);
    }
    bucket
}

fn buckets_page(buckets: Json) -> ResponseTemplate {
    answer(json!({ "buckets": buckets }))
}

#[tokio::test]
async fn buckets_list_create_patch_and_delete_in_their_jurisdiction() {
    let server = MockServer::start().await;
    let route = format!("/accounts/{ACCOUNT}/r2/buckets");
    Mock::given(method("GET"))
        .and(path(route.as_str()))
        .and(header("cf-r2-jurisdiction", "default"))
        .respond_with(buckets_page(json!([bucket_json(
            "backups", "WEUR", "Standard", None
        )])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(route.as_str()))
        .and(header("cf-r2-jurisdiction", "eu"))
        .respond_with(buckets_page(json!([bucket_json(
            "archive",
            "WEUR",
            "InfrequentAccess",
            Some("eu")
        )])))
        .expect(1)
        .mount(&server)
        .await;
    let access = account_access(&server, &[r2::Jurisdiction::Default, r2::Jurisdiction::Eu]);
    let listing = bucket::Kind::list(&access).await.expect("listed");
    expect![[r#"
        backups #default/backups {"jurisdiction":"default","location":"weur","storage_class":"Standard"}
        archive #eu/archive {"jurisdiction":"eu","location":"weur","storage_class":"InfrequentAccess"}
    "#]]
    .assert_eq(&shown(&listing.held));

    let desired = bucket::State {
        jurisdiction: r2::Jurisdiction::Eu,
        location: Some(String::from("weur")),
        storage_class: String::from("Standard"),
    };
    Mock::given(method("POST"))
        .and(path(route.as_str()))
        .and(header("cf-r2-jurisdiction", "eu"))
        .and(body_json(json!({
            "name": "archive", "locationHint": "weur", "storageClass": "Standard",
        })))
        .respond_with(answer(bucket_json(
            "archive",
            "WEUR",
            "Standard",
            Some("eu"),
        )))
        .expect(1)
        .mount(&server)
        .await;
    bucket::Kind::create(&access, &String::from("archive"), &desired)
        .await
        .expect("created");

    Mock::given(method("PATCH"))
        .and(path(format!("{route}/archive")))
        .and(header("cf-r2-jurisdiction", "eu"))
        .and(header("cf-r2-storage-class", "Standard"))
        .respond_with(answer(bucket_json(
            "archive",
            "WEUR",
            "Standard",
            Some("eu"),
        )))
        .expect(1)
        .mount(&server)
        .await;
    bucket::Kind::update(&access, &listing.held[1], &desired)
        .await
        .expect("patched");

    Mock::given(method("DELETE"))
        .and(path(format!("{route}/backups")))
        .and(header("cf-r2-jurisdiction", "default"))
        .respond_with(answer(json!(null)))
        .expect(1)
        .mount(&server)
        .await;
    bucket::Kind::delete(&access, &listing.held[0])
        .await
        .expect("deleted");
}

#[tokio::test]
async fn a_bucket_with_objects_is_refused_its_deletion() {
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path(format!("/accounts/{ACCOUNT}/r2/buckets/backups")))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({
            "success": false, "messages": [], "result": null,
            "errors": [{ "code": 10008, "message": "The bucket you tried to delete is not empty" }],
        })))
        .mount(&server)
        .await;
    let access = account_access(&server, &[r2::Jurisdiction::Default]);
    let held = Held::<bucket::Kind> {
        key: String::from("backups"),
        id: String::from("default/backups"),
        state: bucket::State {
            jurisdiction: r2::Jurisdiction::Default,
            location: None,
            storage_class: String::from("Standard"),
        },
    };
    let failed = bucket::Kind::delete(&access, &held).await;
    assert!(matches!(failed, Err(Failure::Refused(_))), "{failed:?}");
}

#[test]
fn a_bucket_changes_by_replacement_where_its_jurisdiction_or_location_changes() {
    let held = bucket::State {
        jurisdiction: r2::Jurisdiction::Default,
        location: Some(String::from("weur")),
        storage_class: String::from("Standard"),
    };
    let class = bucket::State {
        storage_class: String::from("InfrequentAccess"),
        ..held.clone()
    };
    let eu = bucket::State {
        jurisdiction: r2::Jurisdiction::Eu,
        ..held.clone()
    };
    let enam = bucket::State {
        location: Some(String::from("enam")),
        ..held.clone()
    };
    assert!(!bucket::Kind::replaces(&held, &class));
    assert!(bucket::Kind::replaces(&held, &eu));
    assert!(bucket::Kind::replaces(&held, &enam));

    let bad = toml::from_str::<File>("[buckets.ab]\n").expect("parses");
    let observed = Observed::default();
    let refused = bucket::Kind::desired(&Context {
        account: ACCOUNT,
        file: &bad,
        observed: &observed,
    })
    .expect_err("refused");
    let declaration = refused
        .0
        .downcast_ref::<Declaration>()
        .expect("a declaration");
    assert!(matches!(declaration, Declaration::Bucket { name, .. } if name == "ab"));
}

// A zone and the Cloudflare account through the engine: the zone holds a record its locket does
// not state, its own marked record and another locket's, both unread where its file names no
// owner, and a setting and bot management that differ; the account holds a bucket it declares in
// another storage class and one it does not.
#[tokio::test]
async fn a_zone_and_the_account_plan_through_the_engine() {
    let server = MockServer::start().await;
    zone(&server).await;
    let mut www = dns("A", "www.012.dev", "192.0.2.1");
    www["comment"] = json!("locket own web");
    let mut other = dns("A", "theirs.012.dev", "192.0.2.9");
    other["comment"] = json!("locket other web");
    Mock::given(method("GET"))
        .and(path("/zones/z1/dns_records"))
        .respond_with(page(json!([www, other, dns("TXT", "012.dev", "old")])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/settings"))
        .respond_with(answer(json!([{ "id": "ssl", "value": "full" }])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/bot_management"))
        .respond_with(answer(json!({ "fight_mode": false })))
        .mount(&server)
        .await;
    let route = format!("/accounts/{ACCOUNT}/r2/buckets");
    Mock::given(method("GET"))
        .and(path(route.as_str()))
        .respond_with(buckets_page(json!([
            bucket_json("backups", "WEUR", "Standard", None),
            bucket_json("scratch", "ENAM", "Standard", None),
        ])))
        .mount(&server)
        .await;
    API.with(|api| *api.borrow_mut() = Some(self::api(&server)));
    let mut accounts = Accounts::new();
    accounts
        .add::<Cloudflare>(
            "012.dev",
            "settings = { ssl = \"strict\" }\nbot-management = { fight_mode = true }\n",
            token(),
        )
        .expect("the zone");
    accounts
        .add::<Cloudflare>(
            ACCOUNT,
            "[buckets.backups]\nstorage_class = \"InfrequentAccess\"\n",
            token(),
        )
        .expect("the account");
    let observed = observe(&accounts).await;
    expect![[r#"
        cloudflare/012.dev/setting/ssl update value: full -> strict
        cloudflare/012.dev/bot_management/012.dev update fight_mode: false -> true
        cloudflare/012.dev/dns_record/TXT/012.dev old delete
        cloudflare/0123456789abcdef0123456789abcdef/r2_bucket/backups update storage_class: Standard -> InfrequentAccess
        cloudflare/0123456789abcdef0123456789abcdef/r2_bucket/scratch delete
    "#]]
    .assert_eq(&render(&plan(&accounts, &observed)));
}
