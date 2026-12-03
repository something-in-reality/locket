use crate::kind::Kind as _;
use expect_test::expect;
use secrecy::SecretString;
use serde_json::{Map, Value as Json, json};
use std::sync::Mutex;
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::dns::text;
use super::{
    COMMENT, CONTENT, Call, Client, Failure, Fields, Kind, Listed, Provider as _, Record,
    ResourceKind, ResultInfo, Zone, agrees, same_content,
};
use crate::fixtures::{answer, given};
use crate::plan::differences;

const TOKEN: &str = "cloudflare-test-token";

const DEFAULT: &str = r#"
    settings = { ssl = "strict", browser_cache_ttl = 30, ciphers = ["ECDHE-ECDSA-AES128-GCM-SHA256"] }
    bot-management = { fight_mode = true, sbfm_likely_automated = "allow", ai_agents = { openai_agent = "block" } }
"#;

const WEB: &str = r#"
    [[records]]
    type = "CNAME"
    name = "send.012.dev"
    content = "target.example.net"

    [[records]]
    type = "AAAA"
    name = "v6.012.dev"
    content = "2001:db8::1"
"#;

const MAIL: &str = r#"
    [[records]]
    type = "TXT"
    name = "012.dev"
    content = "v=spf1 include:_spf.example.net -all"

    [[records]]
    type = "MX"
    name = "012.dev"
    content = "aspmx.l.google.com"
    priority = 0
"#;

/// The zone `012.dev` as a test declares it: its file, and the records stated of it.
struct Declared {
    zone: Zone,
    records: Vec<Record>,
}

/// Records in Cloudflare's fields, each `[[records]]`.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Records {
    #[serde(default)]
    records: Vec<Record>,
}

impl Declared {
    /// Returns the resources the records and the zone's file declare, each with its declared
    /// fields.
    fn resources(&self) -> Vec<(Kind, Fields<Json>)> {
        let records = self.records.iter().map(Record::resource);
        records.chain(self.zone.resources()).collect()
    }

    /// Returns the refusal of the first record of `zone` Cloudflare refuses.
    fn validate(&self, zone: &str) -> Result<(), String> {
        self.records
            .iter()
            .try_for_each(|record| record.validate(zone))
    }
}

/// Returns the zone `012.dev` as `default`, its file, and `records`, each text of `[[records]]`,
/// declare it.
fn declared(default: &str, records: &[&str]) -> Declared {
    Declared {
        zone: toml::from_str::<Zone>(default).expect("a zone"),
        records: toml::from_str::<Records>(&records.join("\n"))
            .expect("records")
            .records,
    }
}

/// Reads the zone `012.dev` by `client`, with the kinds `default` and the records declare.
async fn read(client: &Client, default: &str) -> Call<Vec<Listed>> {
    let kinds: Vec<Kind> = declared(default, &[WEB, MAIL])
        .resources()
        .into_iter()
        .map(|(kind, _)| kind)
        .collect();
    client
        .read(&kinds.iter().collect::<Vec<_>>())
        .await
        .map(|listing| listing.listed)
}

/// Returns a held object of the zone at `id`, as an update takes it.
fn listed(id: impl Into<String>) -> Listed {
    Listed {
        kind: ResourceKind::Cloudflare(Kind::BotManagement),
        id: id.into(),
        fields: Fields::new(),
    }
}

fn client(server: &MockServer) -> Client {
    Client::at(
        "012.dev",
        SecretString::from(TOKEN),
        &format!("{}/", server.uri()),
    )
}

/// Returns a list's one page, as Cloudflare answers it: the result and its paging.
fn page(result: Json) -> ResponseTemplate {
    let count = result.as_array().map_or(0, Vec::len);
    ResponseTemplate::new(200).set_body_json(json!({
        "success": true, "errors": [], "messages": [], "result": result,
        "result_info": { "page": 1, "per_page": 100, "count": count, "total_count": count,
                         "total_pages": 1 },
    }))
}

fn failure(status: u16, code: u32, message: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({
        "success": false, "errors": [{ "code": code, "message": message }],
        "messages": [], "result": null,
    }))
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

fn kind(r#type: &str, name: &str, content: Option<&str>) -> Kind {
    Kind::DnsRecord {
        r#type: r#type.into(),
        name: name.into(),
        content: content.map(str::to_owned),
    }
}

#[test]
fn a_list_ends_at_its_total_pages_its_total_count_or_an_empty_page() {
    let info = |value: Json| -> ResultInfo { serde_json::from_value(value).expect("paging") };
    assert!(!info(json!({"total_pages": 2})).is_last(1));
    assert!(info(json!({"total_pages": 2})).is_last(2));
    let counted = info(json!({"per_page": 100, "total_count": 250}));
    assert!(!counted.is_last(2));
    assert!(counted.is_last(3));
    assert!(!ResultInfo::default().is_last(1));
}

#[test]
fn txt_text_joins_quoted_strings_and_leaves_an_unquoted_content() {
    assert_eq!(
        text(r#""v=spf1 " "include:x -all""#),
        "v=spf1 include:x -all"
    );
    assert_eq!(text(r#""a\"b""#), "a\"b");
    assert_eq!(text("plain text"), "plain text");
    assert_eq!(text(r#""open"#), r#""open"#);
    assert_eq!(text(r#""a" b"#), r#""a" b"#);
}

#[test]
fn a_held_value_agrees_by_number_element_and_declared_field() {
    assert!(agrees(&json!(30.0), &json!(30)));
    assert!(!agrees(&json!(31), &json!(30)));
    assert!(agrees(&json!(["a", 1.0]), &json!(["a", 1])));
    assert!(!agrees(&json!(["a"]), &json!(["a", "b"])));
    assert!(agrees(
        &json!({"openai_agent": "block", "muse": "block"}),
        &json!({"openai_agent": "block"})
    ));
    assert!(!agrees(
        &json!({"muse": "block"}),
        &json!({"openai_agent": "block"})
    ));
    assert!(agrees(&json!({}), &json!({"openai_agent": null})));
}

#[tokio::test]
async fn a_zone_is_found_by_name_and_exactly_one_matches() {
    for (found, expected) in [
        (0, "zone `012.dev` not found"),
        (2, "duplicate zone `012.dev`"),
    ] {
        let server = MockServer::start().await;
        let zones: Vec<Json> = (0..found)
            .map(|n| json!({ "id": format!("z{n}"), "name": "012.dev" }))
            .collect();
        Mock::given(method("GET"))
            .and(path("/zones"))
            .and(query_param("name", "012.dev"))
            .respond_with(answer(Json::from(zones)))
            .expect(1)
            .mount(&server)
            .await;
        let Err(Failure::Refused(message)) = read(&client(&server), DEFAULT).await else {
            panic!("{found} zones read");
        };
        assert!(message.contains(expected), "{message}");
    }
}

// The zone's id is looked up by the client's first call and kept for every call after it.
#[tokio::test]
async fn a_client_looks_its_zone_up_once_and_a_failed_lookup_again() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/zones"))
        .respond_with(answer(json!([])))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/zones"))
        .respond_with(answer(json!([{ "id": "z1", "name": "012.dev" }])))
        .expect(1)
        .mount(&server)
        .await;
    let record = json!({
        "id": "r1", "type": "A", "name": "a.012.dev", "content": "192.0.2.1", "ttl": 1,
        "proxied": false,
    });
    for (verb, route) in [
        ("GET", "/zones/z1/dns_records"),
        ("POST", "/zones/z1/dns_records"),
        ("GET", "/zones/z1/dns_records/r1"),
        ("PUT", "/zones/z1/dns_records/r1"),
        ("DELETE", "/zones/z1/dns_records/r1"),
    ] {
        let result = if route.ends_with("dns_records") && verb == "GET" {
            json!([])
        } else {
            record.clone()
        };
        Mock::given(method(verb))
            .and(path(route))
            .respond_with(answer(result))
            .expect(1)
            .mount(&server)
            .await;
    }
    let client = client(&server);
    let a = kind("A", "a.012.dev", Some("192.0.2.1"));
    let refused = read(&client, "").await;
    assert!(matches!(refused, Err(Failure::Refused(_))), "{refused:?}");
    read(&client, "").await.expect("read");
    client.create(&a, &Fields::new()).await.expect("created");
    let update = given(json!({ "ttl": 300 }));
    client
        .update(&a, &listed("r1"), &update)
        .await
        .expect("updated");
    client.delete(&a, "r1").await.expect("deleted");
}

#[tokio::test]
async fn a_listing_pages_until_an_empty_page() {
    let server = MockServer::start().await;
    zone(&server).await;
    for (page, result) in [
        (
            1,
            json!([{ "id": "1", "type": "A", "name": "a.012.dev", "content": "192.0.2.1" }]),
        ),
        (
            2,
            json!([{ "id": "2", "type": "A", "name": "b.012.dev", "content": "192.0.2.2" }]),
        ),
        (3, json!([])),
    ] {
        Mock::given(method("GET"))
            .and(path("/zones/z1/dns_records"))
            .and(query_param("per_page", "100"))
            .and(query_param("page", page.to_string()))
            .respond_with(answer(result))
            .expect(1)
            .mount(&server)
            .await;
    }
    let held = read(&client(&server), "").await.expect("read");
    let ids: Vec<&str> = held.iter().map(|listed| listed.id.as_str()).collect();
    assert_eq!(ids, ["1", "2"]);
}

#[tokio::test]
async fn a_record_name_is_read_in_full_lower_case_without_a_dot() {
    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/dns_records"))
        .respond_with(page(json!([
            { "id": "1", "type": "A", "name": "Cloud.012.dev.", "content": "192.0.2.1" },
            { "id": "2", "type": "A", "name": "www", "content": "192.0.2.2" },
            { "id": "3", "type": "A", "name": "@", "content": "192.0.2.3" },
            { "id": "4", "type": "A", "name": "012.dev", "content": "192.0.2.4" },
        ])))
        .mount(&server)
        .await;
    let held = read(&client(&server), "").await.expect("read");
    let names: Vec<String> = held
        .iter()
        .filter_map(|listed| match &listed.kind {
            ResourceKind::Cloudflare(Kind::DnsRecord { name, .. }) => Some(name.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        names,
        ["cloud.012.dev", "www.012.dev", "012.dev", "012.dev"]
    );
}

// A zone's client reads the records no comment marks and those its own locket marks, each
// with its mark, null for a comment that is none; another locket's records, and every marked
// record of a client of no locket, are not listed.
#[tokio::test]
async fn a_client_reads_unmarked_records_and_its_own_lockets_marked_ones() {
    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/dns_records"))
        .respond_with(page(json!([
            { "id": "1", "type": "A", "name": "a.012.dev", "content": "192.0.2.1",
              "comment": "written by hand" },
            { "id": "2", "type": "A", "name": "b.012.dev", "content": "192.0.2.2",
              "comment": "locket own mail" },
            { "id": "3", "type": "A", "name": "c.012.dev", "content": "192.0.2.3",
              "comment": "locket other mail" },
            { "id": "4", "type": "A", "name": "d.012.dev", "content": "192.0.2.4",
              "comment": null },
        ])))
        .mount(&server)
        .await;
    let comments = |held: Vec<Listed>| -> Vec<(String, Option<Json>)> {
        held.into_iter()
            .map(|listed| (listed.id, listed.fields.get(COMMENT).cloned()))
            .collect()
    };
    let own = client(&server).owned_by(Some("own"));
    assert_eq!(
        comments(read(&own, "").await.expect("read")),
        [
            (String::from("1"), Some(Json::Null)),
            (String::from("2"), Some(Json::from("locket own mail"))),
            (String::from("4"), Some(Json::Null)),
        ]
    );
    let none = comments(read(&client(&server), "").await.expect("read"));
    let ids: Vec<&str> = none.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, ["1", "4"]);
}

#[tokio::test]
async fn content_written_another_way_agrees_with_its_declaration() {
    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/dns_records"))
        .respond_with(page(json!([
            { "id": "1", "type": "CNAME", "name": "send.012.dev",
              "content": "Target.Example.NET.", "ttl": 1, "proxied": false },
            { "id": "2", "type": "TXT", "name": "012.dev",
              "content": "\"v=spf1 \" \"include:_spf.example.net -all\"" },
            { "id": "3", "type": "AAAA", "name": "v6.012.dev",
              "content": "2001:0db8:0000:0000:0000:0000:0000:0001" },
            { "id": "4", "type": "MX", "name": "012.dev",
              "content": "aspmx.l.google.com", "priority": 0, "ttl": 1 },
            { "id": "5", "type": "CNAME", "name": "other.012.dev", "content": "Other.Example." },
        ])))
        .mount(&server)
        .await;
    let held = read(&client(&server), "").await.expect("read");
    let by_id = |id: &str| held.iter().find(|listed| listed.id == id).expect("listed");
    let agrees = |id: &str, declared: &str| {
        let ResourceKind::Cloudflare(kind) = &by_id(id).kind else {
            panic!("a Cloudflare kind");
        };
        kind.agrees(CONTENT, by_id(id).fields.get(CONTENT), &json!(declared))
    };
    assert_eq!(by_id("1").fields["content"], "Target.Example.NET.");
    assert!(agrees("1", "target.example.net"));
    assert!(agrees("2", "v=spf1 include:_spf.example.net -all"));
    assert!(agrees("3", "2001:db8::1"));
    assert!(!agrees("5", "target.example.net"));
    let declared = kind(
        "TXT",
        "012.dev",
        Some("v=spf1 include:_spf.example.net -all"),
    );
    let ResourceKind::Cloudflare(listed) = &by_id("2").kind else {
        panic!("a Cloudflare kind");
    };
    assert!(declared.names(listed));
    assert_eq!(by_id("4").fields["priority"], 0);
    assert_eq!(by_id("4").fields["ttl"], 1);
}

#[test]
fn a_host_name_agrees_up_to_case_and_a_trailing_dot_for_each_type_that_holds_one() {
    for held_type in ["CNAME", "MX", "NS", "PTR"] {
        let agree = |held: &str, declared: &str| same_content(held_type, held, declared);
        assert!(
            agree("Aspmx.L.Google.COM.", "aspmx.l.google.com"),
            "{held_type}"
        );
        assert!(
            agree("aspmx.l.google.com", "aspmx.l.google.com."),
            "{held_type}"
        );
        assert!(
            !agree("aspmx.l.google.com", "alt1.aspmx.l.google.com"),
            "{held_type}"
        );
        assert!(agree(".", "."), "{held_type}");
        assert!(!agree(".", "google.com"), "{held_type}");
    }
    assert!(!same_content("TXT", "ABC", "abc"));
    assert!(!same_content("A", "192.0.2.1.", "192.0.2.1"));
}

#[test]
fn a_host_name_is_declared_as_it_is_written_to_cloudflare() {
    let group = r#"
        [[records]]
        type = "MX"
        name = "012.dev"
        content = "ASPMX.L.GOOGLE.COM."
        priority = 1

        [[records]]
        type = "CNAME"
        name = "send.012.dev"
        content = "Target.Example.NET."
    "#;
    let lines: Vec<String> = declared("", &[group])
        .resources()
        .iter()
        .map(|(kind, fields)| format!("{kind} {}", serde_json::to_string(fields).expect("json")))
        .collect();
    assert_eq!(
        lines,
        [
            r#"dns_record/MX/012.dev aspmx.l.google.com {"priority":1}"#,
            r#"dns_record/CNAME/send.012.dev target.example.net {}"#,
        ]
    );
}

// A name with Unicode labels is declared as written, and keyed in Punycode, the form
// Cloudflare holds it in, as is a host name of a record's content.
#[test]
fn a_unicode_name_is_declared_as_written_and_keyed_in_punycode() {
    let group = r#"
        [[records]]
        type = "A"
        name = "münchen.012.dev"
        content = "192.0.2.1"

        [[records]]
        type = "MX"
        name = "012.dev"
        content = "mail.münchen.example."
        priority = 1
    "#;
    let zone = declared("", &[group]);
    zone.validate("012.dev").expect("valid");
    let lines: Vec<String> = zone
        .resources()
        .iter()
        .map(|(kind, fields)| format!("{kind} {}", serde_json::to_string(fields).expect("json")))
        .collect();
    assert_eq!(
        lines,
        [
            "dns_record/A/xn--mnchen-3ya.012.dev 192.0.2.1 {}",
            r#"dns_record/MX/012.dev mail.xn--mnchen-3ya.example {"priority":1}"#,
        ]
    );
    for name in ["München.012.dev", "münchen.012.dev.", "münchen.example.org"] {
        let group =
            format!("[[records]]\ntype = \"A\"\nname = \"{name}\"\ncontent = \"192.0.2.1\"");
        assert!(
            declared("", &[&group]).validate("012.dev").is_err(),
            "{name}"
        );
    }
}

// A held name is listed in Punycode, whichever form Cloudflare answers it in, and agrees with
// its Unicode declaration.
#[tokio::test]
async fn a_held_unicode_name_is_listed_in_punycode_and_named_by_its_declaration() {
    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/dns_records"))
        .respond_with(page(json!([
            { "id": "1", "type": "A", "name": "xn--mnchen-3ya.012.dev",
              "content": "192.0.2.1" },
            { "id": "2", "type": "A", "name": "Bär.012.dev.", "content": "192.0.2.2" },
        ])))
        .mount(&server)
        .await;
    let held = read(&client(&server), "").await.expect("read");
    let kinds: Vec<&Kind> = held
        .iter()
        .filter_map(|listed| match &listed.kind {
            ResourceKind::Cloudflare(kind) => Some(kind),
            _ => None,
        })
        .collect();
    let declared = kind("A", "xn--mnchen-3ya.012.dev", Some("192.0.2.1"));
    assert!(declared.names(kinds[0]));
    assert_eq!(
        kinds[1].to_string(),
        "dns_record/A/xn--br-via.012.dev 192.0.2.2"
    );
}

// The plan's create of a record carries its kind's defaults: an automatic TTL, unproxied.
#[tokio::test]
async fn a_record_is_created_with_its_kinds_defaults() {
    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("POST"))
        .and(path("/zones/z1/dns_records"))
        .and(body_json(json!({
            "type": "MX", "name": "012.dev", "content": "aspmx.l.google.com", "ttl": 1,
            "proxied": false, "priority": 0,
        })))
        .respond_with(answer(json!({
            "id": "m1", "type": "MX", "name": "012.dev", "content": "aspmx.l.google.com",
        })))
        .expect(1)
        .mount(&server)
        .await;
    let record = kind("MX", "012.dev", Some("aspmx.l.google.com"));
    let mut sent = crate::kind::Kind::defaults(&record);
    sent.extend(given(json!({ "priority": 0 })));
    client(&server)
        .create(&record, &sent)
        .await
        .expect("created");
}

#[tokio::test]
async fn a_proxied_record_takes_ttl_one() {
    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("POST"))
        .and(path("/zones/z1/dns_records"))
        .and(body_json(json!({
            "type": "A", "name": "www.012.dev", "content": "192.0.2.1", "ttl": 1,
            "proxied": true,
        })))
        .respond_with(answer(json!({
            "id": "a1", "type": "A", "name": "www.012.dev", "content": "192.0.2.1",
        })))
        .expect(1)
        .mount(&server)
        .await;
    let client = client(&server);
    let record = kind("A", "www.012.dev", Some("192.0.2.1"));
    client
        .create(&record, &given(json!({ "proxied": true })))
        .await
        .expect("created");
}

#[tokio::test]
async fn an_update_overwrites_the_record_whole_keeping_its_comment_and_tags() {
    let server = MockServer::start().await;
    zone(&server).await;
    let comment = "kept as written";
    Mock::given(method("GET"))
        .and(path("/zones/z1/dns_records/r1"))
        .respond_with(answer(json!({
            "id": "r1", "zone_id": "z1", "zone_name": "012.dev", "type": "A",
            "name": "cloud.012.dev", "content": "192.0.2.1", "ttl": 300, "proxied": false,
            "comment": comment, "tags": ["env:prod"], "priority": null,
            "created_on": "2026-01-01T00:00:00Z", "modified_on": "2026-01-02T00:00:00Z",
            "proxiable": true, "meta": {}, "comment_modified_on": null, "tags_modified_on": null,
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/zones/z1/dns_records/r1"))
        .and(body_json(json!({
            "type": "A", "name": "cloud.012.dev", "content": "192.0.2.1", "ttl": 3600,
            "proxied": false, "comment": comment, "tags": ["env:prod"],
        })))
        .respond_with(answer(json!({
            "id": "r1", "type": "A", "name": "cloud.012.dev", "content": "192.0.2.1",
        })))
        .expect(1)
        .mount(&server)
        .await;
    client(&server)
        .update(
            &kind("A", "cloud.012.dev", Some("192.0.2.1")),
            &listed("r1"),
            &given(json!({ "ttl": 3600 })),
        )
        .await
        .expect("updated");
}

// A record a file declares, held with a host's mark, differs in its comment, and its update
// leaves the mark out of the overwrite, which clears it.
#[tokio::test]
async fn a_file_records_held_mark_is_cleared_by_its_update() {
    let (kind, declared) = Record {
        r#type: declaration::dns::Type::A,
        name: String::from("cloud.012.dev"),
        content: String::from("192.0.2.1"),
        ttl: None,
        proxied: None,
        priority: None,
    }
    .resource();
    let mut declared = declared;
    declared.extend(kind.defaults());
    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/dns_records/r1"))
        .respond_with(answer(json!({
            "id": "r1", "type": "A", "name": "cloud.012.dev", "content": "192.0.2.1",
            "ttl": 1, "proxied": false, "comment": "locket own mail", "tags": [],
        })))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/zones/z1/dns_records/r1"))
        .and(body_json(json!({
            "type": "A", "name": "cloud.012.dev", "content": "192.0.2.1", "ttl": 1,
            "proxied": false, "tags": [],
        })))
        .respond_with(answer(json!({
            "id": "r1", "type": "A", "name": "cloud.012.dev", "content": "192.0.2.1",
            "comment": null,
        })))
        .expect(1)
        .mount(&server)
        .await;
    let updated = client(&server)
        .owned_by(Some("own"))
        .update(&kind, &listed("r1"), &declared)
        .await
        .expect("updated");
    assert_eq!(updated.fields.get(COMMENT), Some(&Json::Null));
}

#[tokio::test]
async fn a_null_comment_is_left_out_and_an_empty_tag_set_is_kept() {
    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/dns_records/r2"))
        .respond_with(answer(json!({
            "id": "r2", "type": "CNAME", "name": "send.012.dev", "content": "target.example.net",
            "ttl": 1, "proxied": false, "comment": null, "tags": [],
        })))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/zones/z1/dns_records/r2"))
        .and(body_json(json!({
            "type": "CNAME", "name": "send.012.dev", "content": "target.example.net",
            "ttl": 300, "proxied": false, "tags": [],
        })))
        .respond_with(answer(json!({
            "id": "r2", "type": "CNAME", "name": "send.012.dev", "content": "target.example.net",
        })))
        .expect(1)
        .mount(&server)
        .await;
    client(&server)
        .update(
            &kind("CNAME", "send.012.dev", None),
            &listed("r2"),
            &given(json!({ "ttl": 300 })),
        )
        .await
        .expect("updated");
}

#[tokio::test]
async fn proxying_an_update_sets_an_automatic_ttl() {
    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/dns_records/r3"))
        .respond_with(answer(json!({
            "id": "r3", "type": "A", "name": "www.012.dev", "content": "192.0.2.1",
            "ttl": 300, "proxied": false,
        })))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/zones/z1/dns_records/r3"))
        .and(body_json(json!({
            "type": "A", "name": "www.012.dev", "content": "192.0.2.1", "ttl": 1, "proxied": true,
        })))
        .respond_with(answer(json!({
            "id": "r3", "type": "A", "name": "www.012.dev", "content": "192.0.2.1",
        })))
        .expect(1)
        .mount(&server)
        .await;
    client(&server)
        .update(
            &kind("A", "www.012.dev", Some("192.0.2.1")),
            &listed("r3"),
            &given(json!({ "proxied": true })),
        )
        .await
        .expect("updated");
}

#[tokio::test]
async fn a_record_is_deleted_by_its_id() {
    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("DELETE"))
        .and(path("/zones/z1/dns_records/r4"))
        .respond_with(answer(json!({ "id": "r4" })))
        .expect(1)
        .mount(&server)
        .await;
    client(&server)
        .delete(&kind("A", "old.012.dev", Some("192.0.2.9")), "r4")
        .await
        .expect("deleted");
}

#[tokio::test]
async fn a_throttled_request_waits_the_retry_after_and_is_sent_again() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/zones"))
        .respond_with(failure(429, 971, "slow down").insert_header("retry-after", "0"))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/zones"))
        .respond_with(answer(json!([{ "id": "z1", "name": "012.dev" }])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/dns_records"))
        .respond_with(answer(json!([])))
        .mount(&server)
        .await;
    assert!(read(&client(&server), "").await.is_ok());
}

#[tokio::test]
async fn a_server_error_is_sent_again_twice_and_then_unknown() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/zones"))
        .respond_with(failure(503, 1000, "unavailable").insert_header("retry-after", "0"))
        .expect(3)
        .mount(&server)
        .await;
    assert!(matches!(
        read(&client(&server), DEFAULT).await,
        Err(Failure::Unknown(_))
    ));
}

#[tokio::test]
// A conflict is sent again and a refusal is not; a create answered with a server error is
// not sent again, as it may have been made.
async fn a_conflict_retries_and_a_refusal_does_not() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/zones"))
        .respond_with(failure(403, 9109, "Invalid access token"))
        .expect(1)
        .mount(&server)
        .await;
    let Err(Failure::Refused(message)) = read(&client(&server), DEFAULT).await else {
        panic!("a refusal");
    };
    assert_eq!(message, "403: 9109: Invalid access token");

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/zones"))
        .respond_with(failure(409, 1, "conflict").insert_header("retry-after", "0"))
        .expect(3)
        .mount(&server)
        .await;
    assert!(read(&client(&server), DEFAULT).await.is_err());

    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("POST"))
        .and(path("/zones/z1/dns_records"))
        .respond_with(failure(500, 1, "no").insert_header("retry-after", "0"))
        .expect(1)
        .mount(&server)
        .await;
    let created = client(&server)
        .create(&kind("A", "a.012.dev", Some("192.0.2.1")), &Fields::new())
        .await;
    assert!(matches!(created, Err(Failure::Unknown(_))), "{created:?}");
}

#[tokio::test]
async fn a_setting_is_patched_with_its_typed_value() {
    let server = MockServer::start().await;
    zone(&server).await;
    for (id, value) in [
        ("ssl", json!("strict")),
        ("browser_cache_ttl", json!(30)),
        ("ciphers", json!(["ECDHE-ECDSA-AES128-GCM-SHA256"])),
        ("nel", json!({ "enabled": true })),
    ] {
        Mock::given(method("PATCH"))
            .and(path(format!("/zones/z1/settings/{id}")))
            .and(body_json(json!({ "value": value })))
            .respond_with(answer(json!({ "id": id, "value": value })))
            .expect(1)
            .mount(&server)
            .await;
        let kind = Kind::Setting { id: id.into() };
        client(&server)
            .update(
                &kind,
                &listed(format!("012.dev/{id}")),
                &given(json!({ "value": value })),
            )
            .await
            .expect("patched");
    }
}

#[tokio::test]
async fn a_setting_the_plan_forbids_surfaces_the_apis_error() {
    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("PATCH"))
        .and(path("/zones/z1/settings/prefetch_preload"))
        .respond_with(failure(
            403,
            1015,
            "You do not have permission to change this setting",
        ))
        .expect(1)
        .mount(&server)
        .await;
    let kind = Kind::Setting {
        id: "prefetch_preload".into(),
    };
    let failed = client(&server)
        .update(
            &kind,
            &listed("012.dev/prefetch_preload"),
            &given(json!({ "value": "on" })),
        )
        .await;
    assert_eq!(
        failed,
        Err(Failure::Refused(String::from(
            "403: 1015: You do not have permission to change this setting"
        )))
    );
}

#[tokio::test]
async fn a_setting_written_another_way_agrees_with_its_declaration() {
    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/dns_records"))
        .respond_with(answer(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/settings"))
        .respond_with(answer(json!([
            { "id": "ssl", "value": "full", "editable": true },
            { "id": "browser_cache_ttl", "value": 30.0, "editable": true },
            { "id": "ciphers", "value": ["ECDHE-ECDSA-AES128-GCM-SHA256"], "editable": false },
        ])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/bot_management"))
        .respond_with(answer(json!({})))
        .mount(&server)
        .await;
    let held = read(&client(&server), DEFAULT).await.expect("read");
    let value = |id: &str| {
        held.iter()
            .find(|listed| listed.id == format!("012.dev/{id}"))
            .expect("listed")
            .fields["value"]
            .clone()
    };
    let setting = |id: &str| Kind::Setting { id: id.into() };
    let agrees =
        |id: &str, declared: Json| setting(id).agrees("value", Some(&value(id)), &declared);
    assert_eq!(value("browser_cache_ttl"), json!(30.0));
    assert!(agrees("browser_cache_ttl", json!(30)));
    assert!(agrees("ciphers", json!(["ECDHE-ECDSA-AES128-GCM-SHA256"])));
    assert!(!agrees("ssl", json!("strict")));
}

// The members of a record and a setting that locket knows and does not read are no surprise;
// `data`, which holds the value of a CAA record, is named.
#[tokio::test]
async fn only_the_members_locket_does_not_know_are_unseen() {
    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/dns_records"))
        .respond_with(page(json!([{
            "id": "1", "type": "CAA", "name": "012.dev",
            "content": "0 issue \"letsencrypt.org\"", "ttl": 1, "proxied": false,
            "proxiable": false, "comment": null, "tags": [], "meta": { "auto_added": false },
            "settings": {}, "private_routing": false, "zone_id": "z1", "zone_name": "012.dev",
            "created_on": "2026-01-01T00:00:00Z", "modified_on": "2026-01-02T00:00:00Z",
            "comment_modified_on": null, "tags_modified_on": null,
            "data": { "flags": 0, "tag": "issue", "value": "letsencrypt.org" },
        }])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/settings"))
        .respond_with(answer(json!([{
            "id": "ssl", "value": "full", "editable": true,
            "modified_on": "2026-01-02T00:00:00Z", "time_remaining": 0,
        }])))
        .mount(&server)
        .await;
    let kinds: Vec<Kind> = declared("settings = { ssl = \"strict\" }", &[])
        .resources()
        .into_iter()
        .map(|(kind, _)| kind)
        .collect();
    let listing = client(&server)
        .read(&kinds.iter().collect::<Vec<_>>())
        .await
        .expect("read");
    let unseen: Vec<&str> = listing.unseen.iter().map(String::as_str).collect();
    assert_eq!(unseen, ["result[].data"]);
}

// A declared setting the zone's list leaves out is read by its id; one Cloudflare answers
// absent is not listed, and one that holds no value is listed without it. Another failure of
// a single read is that setting's failure, and the rest of the zone is read.
#[tokio::test]
async fn a_setting_the_list_leaves_out_is_read_by_its_id() {
    let default = r#"
        [settings]
        ssl = "strict"
        min_tls_version = "1.2"
        no_such_setting = "on"
        odd = "on"
    "#;
    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/dns_records"))
        .respond_with(answer(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/settings"))
        .respond_with(answer(json!([
            { "id": "ssl", "value": "full", "editable": true },
            { "id": "odd", "editable": true },
        ])))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/settings/min_tls_version"))
        .respond_with(answer(json!({ "id": "min_tls_version", "value": "1.2" })))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/settings/no_such_setting"))
        .respond_with(failure(404, 1007, "no such setting"))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    let client = client(&server);
    let held = read(&client, default).await.expect("read");
    let by_id = |id: &str| {
        held.iter()
            .find(|listed| listed.id == format!("012.dev/{id}"))
    };
    assert_eq!(
        by_id("min_tls_version").expect("read alone").fields["value"],
        "1.2"
    );
    assert_eq!(by_id("ssl").expect("listed").fields["value"], "full");
    assert!(by_id("odd").expect("listed bare").fields.is_empty());
    assert!(by_id("no_such_setting").is_none());

    Mock::given(method("GET"))
        .and(path("/zones/z1/settings/no_such_setting"))
        .respond_with(failure(403, 9109, "no access"))
        .expect(1)
        .mount(&server)
        .await;
    let kinds: Vec<Kind> = declared(default, &[WEB, MAIL])
        .resources()
        .into_iter()
        .map(|(kind, _)| kind)
        .collect();
    let listing = client
        .read(&kinds.iter().collect::<Vec<_>>())
        .await
        .expect("the rest of the zone");
    assert!(
        listing
            .listed
            .iter()
            .any(|listed| listed.id == "012.dev/ssl")
    );
    assert_eq!(
        listing.failed,
        [(
            ResourceKind::Cloudflare(Kind::Setting {
                id: String::from("no_such_setting")
            }),
            Failure::Refused(String::from("403: 9109: no access"))
        )]
    );
}

// Bot management is put with the fields it is given alone; a field answered null is not held.
#[tokio::test]
async fn bot_management_puts_the_given_fields_and_holds_no_null_field() {
    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/dns_records"))
        .respond_with(answer(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/settings"))
        .respond_with(answer(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/bot_management"))
        .respond_with(answer(json!({
            "fight_mode": false, "sbfm_likely_automated": null, "enable_js": true,
            "ai_agents": { "openai_agent": "block", "muse": "disabled" },
            "using_latest_model": true,
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/zones/z1/bot_management"))
        .and(body_json(json!({ "fight_mode": true })))
        .respond_with(answer(json!({ "fight_mode": true })))
        .expect(1)
        .mount(&server)
        .await;
    let client = client(&server);
    let held = read(&client, DEFAULT).await.expect("read");
    let bot = held
        .iter()
        .find(|listed| matches!(listed.kind, ResourceKind::Cloudflare(Kind::BotManagement)))
        .expect("bot management");
    assert_eq!(bot.id, "z1");
    assert!(!bot.fields.contains_key("sbfm_likely_automated"));
    let kind = Kind::BotManagement;
    let agrees = |field: &str, declared: Json| kind.agrees(field, bot.fields.get(field), &declared);
    assert!(agrees("ai_agents", json!({ "openai_agent": "block" })));
    assert!(!agrees("fight_mode", json!(true)));
    client
        .update(&kind, bot, &given(json!({ "fight_mode": true })))
        .await
        .expect("put");
}

/// Bot management as a zone holds it: a put sets each field it carries, an object field to the
/// object it carries, and is answered with the whole configuration.
struct Bot(Mutex<Map<String, Json>>);

impl Respond for Bot {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let Ok(Json::Object(put)) = request.body_json::<Json>() else {
            return failure(400, 1, "a put carries an object");
        };
        let mut held = self.0.lock().expect("the configuration");
        held.extend(put);
        answer(Json::Object(held.clone()))
    }
}

// A field the declaration leaves out keeps its value across an update, and so do the members
// of an object field it declares in part.
#[tokio::test]
async fn a_bot_management_setting_left_undeclared_survives_an_update() {
    let held = json!({
        "fight_mode": false, "enable_js": true, "suppress_session_score": true,
        "ai_agents": { "openai_agent": "disabled", "muse": "block" },
        "using_latest_model": true,
    });
    let held: Map<String, Json> = serde_json::from_value(held).expect("a configuration");
    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("PUT"))
        .and(path("/zones/z1/bot_management"))
        .respond_with(Bot(Mutex::new(held.clone())))
        .expect(1)
        .mount(&server)
        .await;
    let before = Listed {
        kind: ResourceKind::Cloudflare(Kind::BotManagement),
        id: String::from("z1"),
        fields: held.into_iter().collect(),
    };
    let declared = given(json!({
        "fight_mode": true, "ai_agents": { "openai_agent": "block" },
    }));
    let updated = client(&server)
        .update(&Kind::BotManagement, &before, &declared)
        .await
        .expect("put");
    let puts: Vec<Json> = server
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .filter(|request| request.method.as_str() == "PUT")
        .map(|request| request.body_json().expect("a JSON body"))
        .collect();
    assert_eq!(
        puts,
        [json!({
            "fight_mode": true, "ai_agents": { "openai_agent": "block", "muse": "block" },
        })]
    );
    assert_eq!(updated.fields["fight_mode"], true);
    assert_eq!(updated.fields["enable_js"], true);
    assert_eq!(updated.fields["suppress_session_score"], true);
    assert_eq!(
        updated.fields["ai_agents"],
        json!({ "openai_agent": "block", "muse": "block" })
    );
}

// The per-category AI controls are declared, read, compared and put: the declared fields
// alone, `ai_agents` with its held agents under the declared one; the answer holds the
// configuration after the put.
#[tokio::test]
async fn bot_managements_ai_controls_are_read_compared_and_put() {
    let default = r#"
        [bot-management]
        ai_training = "block"
        ai_search = "block"
        ai_user = "disabled"
        ai_agents = { openai_agent = "block" }
        content_bots_protection = "block"
        crawler_protection = "enabled"
        is_robots_txt_managed = true
    "#;
    let held = json!({
        "enable_js": false, "fight_mode": false, "ai_bots_protection": "disabled",
        "content_bots_protection": "disabled", "crawler_protection": "disabled",
        "ai_training": "disallow", "ai_search": "disabled", "ai_user": "only_on_ad_pages",
        "ai_agents": { "anthropic_agent": "disabled", "openai_agent": "disabled" },
        "is_robots_txt_managed": false, "cf_robots_variant": "policy_only",
        "ai_bots_migration_opt_out": false, "using_latest_model": true,
        "stale_zone_configuration": { "sbfm_likely_automated": "allow" },
    });
    let put = json!({
        "content_bots_protection": "block", "crawler_protection": "enabled",
        "ai_training": "block", "ai_search": "block", "ai_user": "disabled",
        "ai_agents": { "anthropic_agent": "disabled", "openai_agent": "block" },
        "is_robots_txt_managed": true,
    });
    let after = json!({
        "enable_js": false, "fight_mode": false, "ai_bots_protection": "disabled",
        "content_bots_protection": "block", "crawler_protection": "enabled",
        "ai_training": "block", "ai_search": "block", "ai_user": "disabled",
        "ai_agents": { "anthropic_agent": "disabled", "openai_agent": "block" },
        "is_robots_txt_managed": true, "cf_robots_variant": "policy_only",
        "ai_bots_migration_opt_out": false, "using_latest_model": true,
    });
    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/dns_records"))
        .respond_with(answer(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/bot_management"))
        .respond_with(answer(held))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/zones/z1/bot_management"))
        .and(body_json(put))
        .respond_with(answer(after))
        .expect(1)
        .mount(&server)
        .await;
    let client = client(&server);
    let zone = declared(default, &[]);
    let [(kind, declared)] = zone.resources().try_into().expect("bot management alone");
    let listed = read(&client, default).await.expect("read");
    let bot = listed
        .iter()
        .find(|listed| matches!(listed.kind, ResourceKind::Cloudflare(Kind::BotManagement)))
        .expect("bot management");
    let resource = ResourceKind::Cloudflare(kind.clone());
    let differing: Vec<String> = differences(&resource, &bot.fields, &declared)
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        differing,
        [
            "ai_agents: {\"anthropic_agent\":\"disabled\",\"openai_agent\":\"disabled\"} -> \
             {\"openai_agent\":\"block\"}",
            "ai_search: disabled -> block",
            "ai_training: disallow -> block",
            "ai_user: only_on_ad_pages -> disabled",
            "content_bots_protection: disabled -> block",
            "crawler_protection: disabled -> enabled",
            "is_robots_txt_managed: false -> true",
        ]
    );
    let updated = client.update(&kind, bot, &declared).await.expect("put");
    assert!(differences(&resource, &updated.fields, &declared).is_empty());
}

// A bot management field takes only the values Cloudflare's reference lists, an agent only
// those it names, and no field it does not name writable; each refusal names what it takes.
#[test]
fn a_bot_management_value_cloudflare_does_not_list_is_refused() {
    let mut rendered = String::new();
    for text in [
        r#"bot-management = { ai_training = "allow" }"#,
        r#"bot-management = { ai_agents = { someone_agent = "block" } }"#,
        r#"bot-management = { crawler_protection = "block" }"#,
        "bot-management = { using_latest_model = true }",
    ] {
        let refused = toml::from_str::<Zone>(text).expect_err(text);
        rendered.push_str(&format!("{text}\n  {refused}\n"));
    }
    expect![[r#"
        bot-management = { ai_training = "allow" }
          TOML parse error at line 1, column 34
          |
        1 | bot-management = { ai_training = "allow" }
          |                                  ^^^^^^^
        unknown variant `allow`, expected one of `disabled`, `disallow`, `block`, `only_on_ad_pages`

        bot-management = { ai_agents = { someone_agent = "block" } }
          TOML parse error at line 1, column 34
          |
        1 | bot-management = { ai_agents = { someone_agent = "block" } }
          |                                  ^^^^^^^^^^^^^
        unknown field `someone_agent`, expected one of `anthropic_agent`, `google_agent`, `instinct`, `muse`, `openai_agent`

        bot-management = { crawler_protection = "block" }
          TOML parse error at line 1, column 41
          |
        1 | bot-management = { crawler_protection = "block" }
          |                                         ^^^^^^^
        unknown variant `block`, expected `enabled` or `disabled`

        bot-management = { using_latest_model = true }
          TOML parse error at line 1, column 20
          |
        1 | bot-management = { using_latest_model = true }
          |                    ^^^^^^^^^^^^^^^^^^
        unknown field `using_latest_model`, expected one of `fight_mode`, `enable_js`, `jsd_api_results_enabled`, `ai_bots_protection`, `ai_training`, `ai_search`, `ai_user`, `ai_agents`, `content_bots_protection`, `crawler_protection`, `is_robots_txt_managed`, `bot_preference_sync_enabled`, `cf_robots_variant`, `ai_bots_migration_opt_out`, `optimize_wordpress`, `sbfm_definitely_automated`, `sbfm_likely_automated`, `sbfm_static_resource_protection`, `sbfm_verified_bots`, `auto_update_model`, `bm_cookie_enabled`, `suppress_session_score`

    "#]].assert_eq(&rendered);
}

#[test]
fn a_key_without_content_names_any_content() {
    let record = |content: Option<&str>| kind("A", "cloud.012.dev", content);
    assert!(record(None).names(&record(Some("203.0.113.7"))));
    assert!(record(Some("203.0.113.7")).names(&record(Some("203.0.113.7"))));
    assert!(!record(Some("203.0.113.8")).names(&record(Some("203.0.113.7"))));
    assert!(!record(Some("203.0.113.7")).names(&record(None)));
}

// A record is declared keyed by its content; the plan keys a record alone at its type and
// name by its discriminator's removal, its content then a field.
#[test]
fn a_record_is_declared_keyed_by_its_content() {
    let zone = declared(DEFAULT, &[WEB, MAIL]);
    zone.validate("012.dev").expect("valid");
    let lines: Vec<String> = zone
        .resources()
        .iter()
        .map(|(kind, fields)| format!("{kind} {}", serde_json::to_string(fields).expect("json")))
        .collect();
    assert_eq!(
        lines,
        [
            r#"dns_record/CNAME/send.012.dev target.example.net {}"#,
            r#"dns_record/AAAA/v6.012.dev 2001:db8::1 {}"#,
            r#"dns_record/TXT/012.dev v=spf1 include:_spf.example.net -all {}"#,
            r#"dns_record/MX/012.dev aspmx.l.google.com {"priority":0}"#,
            r#"setting/browser_cache_ttl {"value":30}"#,
            r#"setting/ciphers {"value":["ECDHE-ECDSA-AES128-GCM-SHA256"]}"#,
            r#"setting/ssl {"value":"strict"}"#,
            r#"bot_management {"ai_agents":{"openai_agent":"block"},"fight_mode":true,"sbfm_likely_automated":"allow"}"#,
        ]
    );
    let (key, field, value) = kind("TXT", "_dmarc.012.dev", Some("v=DMARC1; p=none"))
        .discriminator()
        .expect("a record's content discriminates it");
    assert_eq!(key, kind("TXT", "_dmarc.012.dev", None));
    assert_eq!(
        (field.as_str(), value),
        (CONTENT, json!("v=DMARC1; p=none"))
    );
    assert!(Kind::BotManagement.discriminator().is_none());
}

// A zone's file holds its settings and bot management alone: `[[records]]` is refused, with
// where records are stated.
#[test]
fn a_zone_file_refuses_records() {
    let zone: Zone = toml::from_str("[[records]]\ntype = \"A\"").expect("a zone's file");
    let refused = zone
        .validate("accounts/cloudflare/012.dev.toml")
        .expect_err("records");
    expect![[r#"
        unsupported `[[records]]` in `accounts/cloudflare/012.dev.toml`
          help: a zone's file holds its settings alone: state each record in the `locket.dns` of the module that uses its name, or of a module `[locket] modules` lists"#]].assert_eq(&format!(
        "{refused}\n  help: {}",
        refused.help().expect("where records are stated")
    ));
    let zone: Zone = toml::from_str(DEFAULT).expect("a zone's file");
    zone.validate("accounts/cloudflare/012.dev.toml")
        .expect("settings alone");
}

// A record declares what Cloudflare's API accepts: `proxied` of an A, AAAA or CNAME, a TTL of
// 1 or 30 to 86400, a priority of 0 to 65535; each refusal names the values it takes.
#[test]
fn a_record_the_api_always_refuses_is_refused_naming_what_it_takes() {
    let record = |fields: &str| {
        let group =
            format!("[[records]]\nname = \"mail.012.dev\"\ncontent = \"203.0.113.7\"\n{fields}");
        declared("", &[&group]).validate("012.dev")
    };
    let mut rendered = String::new();
    for fields in [
        "type = \"MX\"\nproxied = true",
        "type = \"TXT\"\nproxied = true",
        "type = \"A\"\nproxied = true\nttl = 300",
        "type = \"A\"\nttl = 0",
        "type = \"A\"\nttl = 20",
        "type = \"A\"\nttl = 86401",
        "type = \"MX\"\npriority = 65536",
        "type = \"MX\"\npriority = -1",
    ] {
        let refused = record(fields).expect_err(fields);
        rendered.push_str(&format!("{fields}\n  {refused}\n"));
    }
    expect![[r#"
        type = "MX"
        proxied = true
          invalid `proxied` of MX record `mail.012.dev`: only A, AAAA and CNAME records are proxied
        type = "TXT"
        proxied = true
          invalid `proxied` of TXT record `mail.012.dev`: only A, AAAA and CNAME records are proxied
        type = "A"
        proxied = true
        ttl = 300
          invalid `ttl` `300` of proxied record `mail.012.dev`: must be 1, Cloudflare's automatic
        type = "A"
        ttl = 0
          invalid `ttl` `0` of record `mail.012.dev`: must be 1 or 60 to 86400 (30 to 86400 on an Enterprise zone)
        type = "A"
        ttl = 20
          invalid `ttl` `20` of record `mail.012.dev`: must be 1 or 60 to 86400 (30 to 86400 on an Enterprise zone)
        type = "A"
        ttl = 86401
          invalid `ttl` `86401` of record `mail.012.dev`: must be 1 or 60 to 86400 (30 to 86400 on an Enterprise zone)
        type = "MX"
        priority = 65536
          invalid `priority` `65536` of record `mail.012.dev`: must be 0 to 65535
        type = "MX"
        priority = -1
          invalid `priority` `-1` of record `mail.012.dev`: must be 0 to 65535
    "#]].assert_eq(&rendered);
    for fields in [
        "type = \"A\"\nproxied = true",
        "type = \"A\"\nproxied = true\nttl = 1",
        "type = \"AAAA\"\nproxied = true",
        "type = \"CNAME\"\nproxied = true",
        "type = \"MX\"\nproxied = false",
        "type = \"A\"\nttl = 1",
        "type = \"A\"\nttl = 30",
        "type = \"A\"\nttl = 86400",
        "type = \"MX\"\npriority = 0",
        "type = \"MX\"\npriority = 65535",
    ] {
        record(fields).expect(fields);
    }
}

#[test]
fn a_record_outside_its_zone_or_in_upper_case_is_refused() {
    for name in ["mail.example.org", "Mail.012.dev", "mail.012.dev."] {
        let group =
            format!("[[records]]\ntype = \"A\"\nname = \"{name}\"\ncontent = \"203.0.113.7\"");
        assert!(
            declared("", &[&group]).validate("012.dev").is_err(),
            "{name}"
        );
    }
    for group in [
        "[[records]]\ntype = \"A\"\nname = \"012.dev\"\ncontent = \"x\"\ncomment = \"c\"",
        "[[records]]\ntype = \"SRV\"\nname = \"012.dev\"\ncontent = \"x\"",
        "[[records]]\ntype = \"A\"",
    ] {
        assert!(toml::from_str::<Records>(group).is_err(), "{group}");
    }
    assert!(toml::from_str::<Zone>("[zones.\"012.dev\"]\nsettings = {}").is_err());
}
