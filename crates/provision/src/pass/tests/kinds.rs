//! The kinds an account's files declare, read and changed against Cloudflare, GitHub and Resend
//! served on loopback: each object held without the cluster's id is adopted, marked where its
//! kind holds the id, and brought to its declaration.

use std::collections::BTreeMap;

use secrecy::SecretString;
use serde_json::json;
use wiremock::matchers::{body_json, body_partial_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{Recorded, answer, name, pass};
use crate::declaration::File;
use crate::pass::Accounts;
use crate::plan::{Change, Held};
use crate::provider::DynProvider;
use crate::provider::testing::context;
use crate::record::Provisions;
use crate::{Declaration, Source, cloudflare, github, plan, resend};

const TOKEN: &str = "provider-test-token";

/// An account: its provider, its name, its `default.toml`, and its other files, each by name.
type Files = (
    &'static str,
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
);

/// The declaration of the cluster `012` with `accounts` and no token.
fn declaration(accounts: &[Files]) -> Declaration {
    let id = "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb"
        .parse()
        .expect("an id");
    let sources = accounts
        .iter()
        .map(|&(provider, account, default, files)| Source {
            provider,
            account,
            default,
            files: files.iter().copied().collect(),
        });
    Declaration::new(&name("012"), id, sources, [], BTreeMap::new()).expect("the declaration")
}

/// The accounts of `declaration`, against the APIs `server` serves.
fn accounts(declaration: &Declaration, server: &MockServer) -> Accounts {
    let uri = server.uri();
    let token = || SecretString::from(TOKEN);
    let clients = declaration
        .accounts
        .iter()
        .map(|(key, file)| {
            let client: Box<dyn DynProvider> = match file {
                File::Cloudflare(file) => Box::new(cloudflare::Client::at(
                    file,
                    token(),
                    declaration.mark.clone(),
                    &format!("{uri}/cloudflare/"),
                )),
                File::Github(file) => {
                    Box::new(github::Client::at(file, token(), &format!("{uri}/github/")))
                }
                File::Resend(file) => {
                    Box::new(resend::Client::at(file, token(), &format!("{uri}/resend/")))
                }
                File::Google(_) => panic!("these tests declare no Google account"),
            };
            (key.clone(), Ok(client))
        })
        .collect();
    Accounts { clients }
}

/// Returns the plan's line of each resource that is not unchanged: `<resource> <word>`.
fn words(declaration: &Declaration, provisions: &Provisions, held: &Held) -> Vec<String> {
    let declared = declaration
        .declared(provisions, held, &Default::default())
        .expect("declared");
    plan(&declared, provisions, held)
        .iter()
        .filter(|entry| entry.change != Change::Unchanged)
        .map(|entry| format!("{} {}", entry.resource, entry.word()))
        .collect()
}

/// Asserts no record and no event names the token.
fn names_no_token(recorded: &Recorded) {
    let text = format!("{:?} {:?}", recorded.lines(), recorded.events);
    assert!(!text.contains(TOKEN), "{text}");
}

/// A GitHub answer of `body`.
fn ok(body: serde_json::Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

const ZONE: &str = r#"
settings = { ssl = "strict" }
bot-management = { fight_mode = false }
"#;

const MAIL: &str = r#"
[[records]]
type = "MX"
name = "012.dev"
content = "aspmx.l.google.com"
priority = 1
ttl = 3600

[[records]]
type = "TXT"
name = "012.dev"
content = '"v=spf1 -all"'
"#;

const SEND: &str = r#"
[[records]]
type = "CNAME"
name = "send.012.dev"
content = "send.example.net"
"#;

// A zone's records, settings and bot management: a record held without the mark is adopted with
// its comment written and its TTL set; a missing record is created marked; a setting and the bot
// management are adopted and set with no mark; a marked record no declaration names is deleted;
// an unmarked record no declaration names is planned unmanaged and left alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_zone_is_adopted_and_brought_to_its_declaration() {
    let server = MockServer::start().await;
    let declaration = declaration(&[(
        "cloudflare",
        "012.dev",
        ZONE,
        &[("mail", MAIL), ("send", SEND)],
    )]);
    let mark = declaration.mark.to_string();
    let bearer = format!("Bearer {TOKEN}");
    Mock::given(method("GET"))
        .and(path("/cloudflare/zones"))
        .and(query_param("name", "012.dev"))
        .and(header("authorization", bearer.as_str()))
        .respond_with(answer(json!([{ "id": "zone-1", "name": "012.dev" }])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/cloudflare/zones/zone-1/dns_records"))
        .and(query_param("per_page", "100"))
        .and(query_param("page", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true, "errors": [], "messages": [],
            "result": [
                { "id": "mx-1", "type": "MX", "name": "012.dev", "content": "aspmx.l.google.com",
                  "priority": 1, "ttl": 300, "proxied": false, "comment": null },
                { "id": "cname-1", "type": "CNAME", "name": "send.012.dev",
                  "content": "send.example.net", "ttl": 1, "proxied": false },
                { "id": "www-1", "type": "A", "name": "www.012.dev", "content": "198.51.100.1",
                  "ttl": 1, "proxied": true, "comment": "someone else's" },
                { "id": "old-1", "type": "TXT", "name": "old.012.dev", "content": "\"stale\"",
                  "ttl": 1, "proxied": false, "comment": mark },
            ],
            "result_info": { "page": 1, "per_page": 100, "count": 4, "total_count": 4 },
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/cloudflare/zones/zone-1/settings"))
        .respond_with(answer(json!([
            { "id": "ssl", "value": "full", "editable": true },
            { "id": "tls_1_3", "value": "on", "editable": true },
        ])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/cloudflare/zones/zone-1/bot_management"))
        .respond_with(answer(json!({ "fight_mode": true, "enable_js": false })))
        .expect(1)
        .mount(&server)
        .await;
    for (record, held) in [
        (
            "mx-1",
            json!({
                "id": "mx-1", "type": "MX", "name": "012.dev", "content": "aspmx.l.google.com",
                "priority": 1, "ttl": 300, "proxied": false, "comment": null,
            }),
        ),
        (
            "cname-1",
            json!({
                "id": "cname-1", "type": "CNAME", "name": "send.012.dev",
                "content": "send.example.net", "ttl": 1, "proxied": false,
            }),
        ),
    ] {
        let at = format!("/cloudflare/zones/zone-1/dns_records/{record}");
        Mock::given(method("GET"))
            .and(path(at.as_str()))
            .respond_with(answer(held))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path(at.as_str()))
            .and(body_partial_json(json!({ "comment": mark })))
            .respond_with(answer(json!({
                "id": record, "type": "MX", "name": "012.dev", "content": "x",
            })))
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("PUT"))
        .and(path("/cloudflare/zones/zone-1/dns_records/mx-1"))
        .and(body_partial_json(json!({ "ttl": 3600, "priority": 1 })))
        .respond_with(answer(json!({
            "id": "mx-1", "type": "MX", "name": "012.dev", "content": "aspmx.l.google.com",
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/cloudflare/zones/zone-1/dns_records"))
        .and(body_json(json!({
            "type": "TXT", "name": "012.dev", "content": "\"v=spf1 -all\"", "ttl": 1,
            "proxied": false, "comment": mark,
        })))
        .respond_with(answer(json!({
            "id": "txt-1", "type": "TXT", "name": "012.dev", "content": "\"v=spf1 -all\"",
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/cloudflare/zones/zone-1/settings/ssl"))
        .and(body_json(json!({ "value": "strict" })))
        .respond_with(answer(json!({ "id": "ssl", "value": "strict" })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/cloudflare/zones/zone-1/bot_management"))
        .and(body_json(json!({ "fight_mode": false })))
        .respond_with(answer(json!({ "fight_mode": false })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/cloudflare/zones/zone-1/dns_records/old-1"))
        .respond_with(answer(json!({ "id": "old-1" })))
        .expect(1)
        .mount(&server)
        .await;

    let accounts = accounts(&declaration, &server);
    let provisions = Provisions::default();
    let held = accounts.read(&provisions).await;
    assert_eq!(
        words(&declaration, &provisions, &held),
        [
            "cloudflare/012.dev/dns_record/012.dev/A/www.012.dev 198.51.100.1 unmanaged",
            "cloudflare/012.dev/dns_record/012.dev/CNAME/send.012.dev adopt",
            "cloudflare/012.dev/dns_record/012.dev/MX/012.dev aspmx.l.google.com adopt",
            "cloudflare/012.dev/dns_record/012.dev/TXT/012.dev \"v=spf1 -all\" new",
            "cloudflare/012.dev/setting/012.dev/ssl adopt",
            "cloudflare/012.dev/bot_management/012.dev adopt",
            "cloudflare/012.dev/dns_record/012.dev/TXT/old.012.dev \"stale\" removed",
        ]
    );
    let (passed, recorded) = pass(&accounts, &declaration, &provisions, &held, true).await;
    assert_eq!(passed.stopped, None);
    assert_eq!(
        recorded.lines(),
        [
            "cloudflare/012.dev/dns_record/012.dev/CNAME/send.012.dev import",
            "cloudflare/012.dev/dns_record/012.dev/CNAME/send.012.dev import cname-1",
            "cloudflare/012.dev/dns_record/012.dev/MX/012.dev aspmx.l.google.com import",
            "cloudflare/012.dev/dns_record/012.dev/MX/012.dev aspmx.l.google.com import mx-1",
            "cloudflare/012.dev/dns_record/012.dev/MX/012.dev aspmx.l.google.com update",
            "cloudflare/012.dev/dns_record/012.dev/MX/012.dev aspmx.l.google.com update mx-1",
            "cloudflare/012.dev/dns_record/012.dev/TXT/012.dev \"v=spf1 -all\" create",
            "cloudflare/012.dev/dns_record/012.dev/TXT/012.dev \"v=spf1 -all\" create txt-1",
            "cloudflare/012.dev/setting/012.dev/ssl import",
            "cloudflare/012.dev/setting/012.dev/ssl import 012.dev/ssl",
            "cloudflare/012.dev/setting/012.dev/ssl update",
            "cloudflare/012.dev/setting/012.dev/ssl update 012.dev/ssl",
            "cloudflare/012.dev/bot_management/012.dev import",
            "cloudflare/012.dev/bot_management/012.dev import zone-1",
            "cloudflare/012.dev/bot_management/012.dev update",
            "cloudflare/012.dev/bot_management/012.dev update zone-1",
            "cloudflare/012.dev/dns_record/012.dev/TXT/old.012.dev \"stale\" delete",
            "cloudflare/012.dev/dns_record/012.dev/TXT/old.012.dev \"stale\" delete old-1",
        ]
    );
    names_no_token(&recorded);
    let owned = recorded.fold();
    assert_eq!(owned.iter().count(), 5);
}

// A setting the zone does not hold cannot be created: its step fails.
#[test]
fn a_setting_the_zone_lacks_fails() {
    let declaration = declaration(&[(
        "cloudflare",
        "012.dev",
        "settings = { no_such_setting = \"on\" }",
        &[],
    )]);
    let held = Held::from([(
        (crate::record::Provider::Cloudflare, String::from("012.dev")),
        Ok(Vec::new()),
    )]);
    let declared = declaration
        .declared(&Provisions::default(), &held, &Default::default())
        .expect("declared");
    let entries = plan(&declared, &Provisions::default(), &held);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].word(), "failed");
}

const ORGANIZATION: &str = r#"
[organization]
blog = "012.dev"

[members.someone]
role = "admin"

[repository]
visibility = "private"
"#;

const NOTES: &str = r#"
description = "Notes"

[deploy-keys."read"]
key = "ssh-ed25519 BBBB"
read_only = true
"#;

/// The organization `012-dev` with the repositories `website` and `fresh`, and the user
/// `someone` with `notes`.
const OWNERS: [Files; 2] = [
    (
        "github",
        "012-dev",
        ORGANIZATION,
        &[("website", "description = \"012.dev\""), ("fresh", "")],
    ),
    ("github", "someone", "", &[("notes", NOTES)]),
];

// An organization and a user: the organization's settings, a membership and the repositories
// GitHub holds are adopted with no mark and set where they differ; a missing repository is
// created private, then given its fields; a deploy key whose key differs is adopted, deleted and
// created again; the user's undeclared repository is planned unmanaged and left alone.
#[tokio::test(flavor = "multi_thread")]
async fn owners_are_adopted_and_brought_to_their_declaration() {
    let server = MockServer::start().await;
    let declaration = declaration(&OWNERS);
    let bearer = format!("Bearer {TOKEN}");
    Mock::given(method("GET"))
        .and(path("/github/users/012-dev"))
        .and(header("authorization", bearer.as_str()))
        .and(header("accept", "application/vnd.github+json"))
        .and(header("x-github-api-version", "2022-11-28"))
        .respond_with(ok(
            json!({ "login": "012-dev", "id": 7, "type": "Organization" }),
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/github/users/someone"))
        .respond_with(ok(json!({ "login": "someone", "id": 5, "type": "User" })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/github/user"))
        .respond_with(ok(json!({ "login": "someone", "id": 5, "type": "User" })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/github/orgs/012-dev"))
        .respond_with(ok(json!({
            "login": "012-dev", "id": 7, "name": "012", "blog": "old.example",
            "billing_email": "billing@example.org",
        })))
        .expect(1)
        .mount(&server)
        .await;
    for (role, members) in [
        ("admin", json!([])),
        ("member", json!([{ "login": "someone", "id": 5 }])),
    ] {
        Mock::given(method("GET"))
            .and(path("/github/orgs/012-dev/members"))
            .and(query_param("role", role))
            .respond_with(ok(members))
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/github/orgs/012-dev/repos"))
        .and(query_param("type", "all"))
        .respond_with(ok(json!([{
            "id": 21, "name": "website", "owner": { "login": "012-dev" },
            "description": "012.dev", "visibility": "private", "has_issues": true,
            "archived": false,
        }])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/github/user/repos"))
        .and(query_param("affiliation", "owner"))
        .respond_with(ok(json!([
            { "id": 31, "name": "notes", "owner": { "login": "someone" },
              "description": "Notes", "visibility": "private" },
            { "id": 32, "name": "other", "owner": { "login": "someone" },
              "description": null, "visibility": "public" },
        ])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/github/repos/someone/notes/keys"))
        .respond_with(ok(json!([
            { "id": 41, "title": "read", "key": "ssh-ed25519 AAAA", "read_only": true },
        ])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/github/orgs/012-dev"))
        .and(body_json(json!({ "blog": "012.dev" })))
        .respond_with(ok(json!({ "login": "012-dev", "id": 7 })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/github/orgs/012-dev/memberships/someone"))
        .and(body_json(json!({ "role": "admin" })))
        .respond_with(ok(json!({ "state": "active", "role": "admin" })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/github/orgs/012-dev/repos"))
        .and(body_json(json!({ "name": "fresh", "private": true })))
        .respond_with(
            ResponseTemplate::new(201).set_body_json(json!({ "id": 22, "name": "fresh" })),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/github/repos/012-dev/fresh"))
        .and(body_json(json!({ "visibility": "private" })))
        .respond_with(ok(json!({ "id": 22, "name": "fresh" })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/github/repos/someone/notes/keys/41"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/github/repos/someone/notes/keys"))
        .and(body_json(
            json!({ "title": "read", "key": "ssh-ed25519 BBBB", "read_only": true }),
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 42, "title": "read", "key": "ssh-ed25519 BBBB", "read_only": true,
        })))
        .expect(1)
        .mount(&server)
        .await;

    let accounts = accounts(&declaration, &server);
    let provisions = Provisions::default();
    let held = accounts.read(&provisions).await;
    assert_eq!(
        words(&declaration, &provisions, &held),
        [
            "github/012-dev/organization/012-dev adopt",
            "github/012-dev/membership/012-dev/someone adopt",
            "github/012-dev/repository/012-dev/fresh new",
            "github/012-dev/repository/012-dev/website adopt",
            "github/someone/repository/someone/notes adopt",
            "github/someone/repository/someone/other unmanaged",
            "github/someone/deploy_key/someone/notes/read adopt",
        ]
    );
    let (passed, recorded) = pass(&accounts, &declaration, &provisions, &held, true).await;
    assert_eq!(passed.stopped, None);
    assert_eq!(
        recorded.lines(),
        [
            "github/012-dev/organization/012-dev import",
            "github/012-dev/organization/012-dev import 7",
            "github/012-dev/organization/012-dev update",
            "github/012-dev/organization/012-dev update 7",
            "github/012-dev/membership/012-dev/someone import",
            "github/012-dev/membership/012-dev/someone import 012-dev/someone",
            "github/012-dev/membership/012-dev/someone update",
            "github/012-dev/membership/012-dev/someone update 012-dev/someone",
            "github/012-dev/repository/012-dev/fresh create",
            "github/012-dev/repository/012-dev/fresh create 22",
            "github/012-dev/repository/012-dev/website import",
            "github/012-dev/repository/012-dev/website import 21",
            "github/someone/repository/someone/notes import",
            "github/someone/repository/someone/notes import 31",
            "github/someone/deploy_key/someone/notes/read import",
            "github/someone/deploy_key/someone/notes/read import 41",
            "github/someone/deploy_key/someone/notes/read delete",
            "github/someone/deploy_key/someone/notes/read delete 41",
            "github/someone/deploy_key/someone/notes/read create",
            "github/someone/deploy_key/someone/notes/read create 42",
        ]
    );
    names_no_token(&recorded);
    assert_eq!(recorded.fold().iter().count(), 6);
}

// A user other than the token's lists no private repositories: the account fails to read.
#[tokio::test(flavor = "multi_thread")]
async fn a_user_other_than_the_tokens_fails_the_read() {
    let server = MockServer::start().await;
    let declaration = declaration(&[("github", "someone-else", "", &[("notes", "")])]);
    Mock::given(method("GET"))
        .and(path("/github/users/someone-else"))
        .respond_with(ok(
            json!({ "login": "someone-else", "id": 6, "type": "User" }),
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/github/user"))
        .respond_with(ok(json!({ "login": "someone", "id": 5, "type": "User" })))
        .mount(&server)
        .await;
    let accounts = accounts(&declaration, &server);
    let held = accounts.read(&Provisions::default()).await;
    let read = &held[&(
        crate::record::Provider::Github,
        String::from("someone-else"),
    )];
    assert!(
        read.as_ref()
            .is_err_and(|message| message.contains("the token is `someone`'s")),
        "{read:?}"
    );
}

/// Mounts on `server` an organization `012-dev` with no members and one repository, `old`,
/// held as 23, which the PATCH that archives it answers `archives` times.
async fn removed_repository(server: &MockServer, archives: u64) {
    Mock::given(method("GET"))
        .and(path("/github/users/012-dev"))
        .respond_with(ok(
            json!({ "login": "012-dev", "id": 7, "type": "Organization" }),
        ))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/github/orgs/012-dev"))
        .respond_with(ok(json!({ "login": "012-dev", "id": 7 })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/github/orgs/012-dev/members"))
        .respond_with(ok(json!([])))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/github/orgs/012-dev/repos"))
        .respond_with(ok(json!([{
            "id": 23, "name": "old", "owner": { "login": "012-dev" }, "archived": false,
        }])))
        .mount(server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/github/repos/012-dev/old"))
        .and(body_json(json!({ "archived": true })))
        .respond_with(ok(json!({ "id": 23, "name": "old", "archived": true })))
        .expect(archives)
        .mount(server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/github/repos/012-dev/old"))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(server)
        .await;
}

// A repository the cluster owns and no longer declares asks `archive`: agreed to, it is
// archived and orphaned, and never deleted; not agreed to, it is orphaned with no call.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_repository_is_archived_or_orphaned_and_never_deleted() {
    let declaration = declaration(&[("github", "012-dev", "", &[])]);
    let repository = crate::Resource {
        account: String::from("012-dev"),
        kind: crate::Kind::Github(github::Kind::Repository {
            owner: "012-dev".into(),
            name: "old".into(),
        }),
    };
    let provisions = Recorded {
        provisions: vec![crate::Provision {
            resource: repository.clone(),
            action: crate::Action::Create,
            outcome: Some(crate::Outcome::Done("23".into())),
        }],
        events: Vec::new(),
    }
    .fold();
    for (agree, archives, lines) in [
        (
            true,
            1,
            &[
                "github/012-dev/repository/012-dev/old update",
                "github/012-dev/repository/012-dev/old update 23",
                "github/012-dev/repository/012-dev/old orphan",
            ][..],
        ),
        (
            false,
            0,
            &["github/012-dev/repository/012-dev/old orphan"][..],
        ),
    ] {
        let server = MockServer::start().await;
        removed_repository(&server, archives).await;
        let accounts = accounts(&declaration, &server);
        let held = accounts.read(&provisions).await;
        let declared = declaration
            .declared(&provisions, &held, &Default::default())
            .expect("declared");
        let entries = plan(&declared, &provisions, &held);
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert_eq!(entries[0].resource, repository);
        assert_eq!(entries[0].word(), "removed");
        assert_eq!(entries[0].asks(), Some("archive"));
        assert_eq!(
            entries[0].detail(),
            "archives the repository, then ends the cluster's ownership of it"
        );
        let (passed, recorded) = pass(&accounts, &declaration, &provisions, &held, agree).await;
        assert_eq!(passed.stopped, None);
        assert_eq!(recorded.lines(), lines);
        assert_eq!(recorded.fold().get(&repository), None);
    }
}

// GitHub's client refuses to delete a repository whatever asks it.
#[tokio::test(flavor = "multi_thread")]
async fn githubs_client_deletes_no_repository() {
    let declaration = declaration(&[("github", "012-dev", "", &[])]);
    let server = MockServer::start().await;
    removed_repository(&server, 0).await;
    let accounts = accounts(&declaration, &server);
    let Some(Ok(client)) = accounts
        .clients
        .get(&(crate::record::Provider::Github, String::from("012-dev")))
    else {
        panic!("a GitHub client");
    };
    let kind = crate::record::Kind::Github(github::Kind::Repository {
        owner: "012-dev".into(),
        name: "old".into(),
    });
    let refused = client
        .delete(&mut context(), &kind, "23")
        .await
        .expect_err("refused");
    assert!(
        refused.message().contains("deletes no repository"),
        "{refused:?}"
    );
}

// An account's read lists the domains the cluster owns in it beside those it declares, so an
// owned domain no longer declared is planned removed, and another domain is not read.
#[tokio::test(flavor = "multi_thread")]
async fn an_owned_domain_no_longer_declared_is_read() {
    let server = MockServer::start().await;
    let declaration = declaration(&[("resend", "012.dev", "region = \"us-east-1\"", &[])]);
    Mock::given(method("GET"))
        .and(path("/resend/domains"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list",
            "data": [
                { "id": "d-1", "name": "012.dev", "status": "verified", "region": "us-east-1",
                  "created_at": "2026-01-01T00:00:00.000Z" },
                { "id": "d-2", "name": "old.012.dev", "status": "verified",
                  "region": "us-east-1", "created_at": "2026-01-01T00:00:00.000Z" },
                { "id": "d-3", "name": "other.dev", "status": "verified", "region": "us-east-1",
                  "created_at": "2026-01-01T00:00:00.000Z" },
            ],
        })))
        .expect(1)
        .mount(&server)
        .await;
    for (id, name) in [("d-1", "012.dev"), ("d-2", "old.012.dev")] {
        Mock::given(method("GET"))
            .and(path(format!("/resend/domains/{id}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "object": "domain", "id": id, "name": name, "status": "verified",
                "region": "us-east-1", "records": [],
            })))
            .expect(1)
            .mount(&server)
            .await;
    }
    let domain = |name: &str| crate::record::Resource {
        account: String::from("012.dev"),
        kind: crate::record::Kind::Resend(resend::Kind::Domain {
            name: String::from(name),
        }),
    };
    let mut provisions = Provisions::default();
    for (offset, (name, id)) in [("012.dev", "d-1"), ("old.012.dev", "d-2")]
        .into_iter()
        .enumerate()
    {
        provisions.insert(log::Record {
            offset: log::Offset::from(offset as u64 + 1),
            time: "2026-11-19T03:09:12Z".parse().expect("a time"),
            author: "ebaa9f5f7f2559d8cc403adfaecdf7385e66f00746721c8201f4548b3167aa98"
                .parse()
                .expect("an endpoint id"),
            payload: crate::record::Provision {
                resource: domain(name),
                action: crate::record::Action::Create,
                outcome: Some(crate::record::Outcome::Done(String::from(id))),
            },
        });
    }
    let held = accounts(&declaration, &server).read(&provisions).await;
    assert_eq!(
        words(&declaration, &provisions, &held),
        [format!("{} removed", domain("old.012.dev"))]
    );
}

// A cluster that declares no provider file and no instance, and owns nothing, reads nothing and
// plans nothing.
#[tokio::test(flavor = "multi_thread")]
async fn an_empty_cluster_plans_nothing_and_calls_no_provider() {
    let server = MockServer::start().await;
    let declaration = declaration(&[]);
    let accounts = accounts(&declaration, &server);
    let provisions = Provisions::default();
    let held = accounts.read(&provisions).await;
    assert!(held.is_empty(), "{held:?}");
    let declared = declaration
        .declared(&provisions, &held, &Default::default())
        .expect("declared");
    assert!(plan(&declared, &provisions, &held).is_empty());
    let requests = server.received_requests().await.expect("requests recorded");
    assert!(requests.is_empty(), "{requests:?}");
}

/// The domains `012.dev` and `mail.012.dev`, each an account.
const DOMAINS: [Files; 2] = [
    ("resend", "012.dev", "region = \"ap-northeast-1\"", &[]),
    ("resend", "mail.012.dev", "region = \"us-east-1\"", &[]),
];

// A domain held in another region is adopted, deleted and created in its own; a missing domain
// is created; once owned, a domain that is not verified is asked to verify.
#[tokio::test(flavor = "multi_thread")]
async fn domains_are_adopted_created_and_verified() {
    let server = MockServer::start().await;
    let declaration = declaration(&DOMAINS);
    let bearer = format!("Bearer {TOKEN}");
    Mock::given(method("GET"))
        .and(path("/resend/domains"))
        .and(header("authorization", bearer.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list",
            "data": [{
                "id": "d-1", "name": "012.dev", "status": "pending", "region": "us-east-1",
                "created_at": "2026-01-01T00:00:00.000Z",
            }],
        })))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/resend/domains/d-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "domain", "id": "d-1", "name": "012.dev", "status": "pending",
            "region": "us-east-1", "records": [],
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/resend/domains/d-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "domain", "id": "d-1", "deleted": true,
        })))
        .expect(1)
        .mount(&server)
        .await;
    for (domain, region, id) in [
        ("012.dev", "ap-northeast-1", "d-2"),
        ("mail.012.dev", "us-east-1", "d-3"),
    ] {
        Mock::given(method("POST"))
            .and(path("/resend/domains"))
            .and(body_partial_json(
                json!({ "name": domain, "region": region }),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": id, "name": domain, "status": "not_started", "region": region,
                "created_at": "2026-01-01 00:00:00.000000+00",
                "capabilities": { "sending": "enabled", "receiving": "disabled" },
                "records": [],
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/resend/domains/{id}/verify")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "object": "domain", "id": id,
            })))
            .expect(1)
            .mount(&server)
            .await;
    }

    let accounts = accounts(&declaration, &server);
    let provisions = Provisions::default();
    let held = accounts.read(&provisions).await;
    let declared = declaration
        .declared(&provisions, &held, &Default::default())
        .expect("declared");
    let entries = plan(&declared, &provisions, &held);
    assert_eq!(entries[0].word(), "adopt");
    assert_eq!(
        entries[0].detail(),
        "d-1 is held without the cluster's id; region: us-east-1 -> ap-northeast-1, status: \
         pending -> verified; deletes it, then creates it"
    );
    let (passed, recorded) = pass(&accounts, &declaration, &provisions, &held, true).await;
    assert_eq!(passed.stopped, None);
    assert_eq!(
        recorded.lines(),
        [
            "resend/012.dev/domain/012.dev import",
            "resend/012.dev/domain/012.dev import d-1",
            "resend/012.dev/domain/012.dev delete",
            "resend/012.dev/domain/012.dev delete d-1",
            "resend/012.dev/domain/012.dev create",
            "resend/012.dev/domain/012.dev create d-2",
            "resend/mail.012.dev/domain/mail.012.dev create",
            "resend/mail.012.dev/domain/mail.012.dev create d-3",
        ]
    );
    names_no_token(&recorded);

    let verifying = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/resend/domains"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list",
            "data": [
                { "id": "d-2", "name": "012.dev", "status": "not_started", "region": "ap-northeast-1" },
                { "id": "d-3", "name": "mail.012.dev", "status": "verified", "region": "us-east-1" },
            ],
        })))
        .expect(2)
        .mount(&verifying)
        .await;
    for (id, name, status, region) in [
        ("d-2", "012.dev", "not_started", "ap-northeast-1"),
        ("d-3", "mail.012.dev", "verified", "us-east-1"),
    ] {
        Mock::given(method("GET"))
            .and(path(format!("/resend/domains/{id}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "object": "domain", "id": id, "name": name, "status": status,
                "region": region, "records": [],
            })))
            .expect(1)
            .mount(&verifying)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/resend/domains/d-2/verify"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "domain", "id": "d-2",
        })))
        .expect(1)
        .mount(&verifying)
        .await;
    let provisions = recorded.fold();
    let accounts = self::accounts(&declaration, &verifying);
    let held = accounts.read(&provisions).await;
    assert_eq!(
        words(&declaration, &provisions, &held),
        ["resend/012.dev/domain/012.dev changes"]
    );
    let (passed, recorded) = pass(&accounts, &declaration, &provisions, &held, true).await;
    assert_eq!(passed.stopped, None);
    assert_eq!(
        recorded.lines(),
        [
            "resend/012.dev/domain/012.dev update",
            "resend/012.dev/domain/012.dev update d-2",
        ]
    );
}

// Two declarations of one object are refused: an instance's `A` record and a declared `A` record
// at its name, or one record declared twice.
#[test]
fn one_object_declared_twice_is_refused() {
    let id = "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb"
        .parse()
        .expect("an id");
    let record = "[[records]]\ntype = \"A\"\nname = \"cloud.012.dev\"\ncontent = \
                  \"203.0.113.7\"";
    let refused = Declaration::new(
        &name("012"),
        id,
        [Source {
            provider: "cloudflare",
            account: "012.dev",
            default: "",
            files: BTreeMap::from([("mail", record), ("web", record)]),
        }],
        [],
        BTreeMap::new(),
    )
    .expect_err("one record twice");
    assert!(
        refused.to_string().contains("names the object"),
        "{refused}"
    );

    let instance = toml::from_str(
        "google = { machine-type = \"e2-micro\", zone = \"us-west1-b\", boot-disk-size = 30, \
         hostname = \"cloud.012.dev\" }",
    )
    .expect("an instance");
    let refused = Declaration::new(
        &name("012"),
        id,
        [
            Source {
                provider: "google",
                account: "012",
                default: "project = \"belmont-012\"",
                files: BTreeMap::new(),
            },
            Source {
                provider: "cloudflare",
                account: "012.dev",
                default: "",
                files: BTreeMap::from([("web", record)]),
            },
        ],
        [],
        BTreeMap::from([(name("cloud"), instance)]),
    )
    .expect_err("an instance's record declared again");
    assert!(
        refused.to_string().contains("names the object"),
        "{refused}"
    );
}

// Every account of a provider opens with the provider's one token,
// `clusters/<cluster>/providers/<provider>/token.secret`: sealed, each account holds a client;
// missing, each holds why, naming the token's path.
#[tokio::test(flavor = "multi_thread")]
async fn every_account_of_a_provider_opens_with_its_providers_token() {
    use identity::{Format as _, Root, Seed};

    use crate::record::Provider;

    const PATH: &str = "clusters/012/providers/github/token.secret";
    let root = Seed::<Root>::generate();
    let missing = declaration(&OWNERS).open(&root);
    let sealed = root.seal(&[PATH.as_bytes()], TOKEN.as_bytes()).encode();
    let id = "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb"
        .parse()
        .expect("an id");
    let sources = OWNERS
        .iter()
        .map(|&(provider, account, default, files)| Source {
            provider,
            account,
            default,
            files: files.iter().copied().collect(),
        });
    let opened = Declaration::new(
        &name("012"),
        id,
        sources,
        [("github", sealed.as_slice())],
        BTreeMap::new(),
    )
    .expect("the declaration")
    .open(&root);
    for account in ["012-dev", "someone"] {
        let key = (Provider::Github, String::from(account));
        let Some(Err(message)) = missing.clients.get(&key) else {
            panic!("{account}: no refusal");
        };
        assert!(message.contains(PATH), "{account}: {message}");
        assert!(
            matches!(
                opened.clients.get(&key),
                Some(Ok(client)) if format!("{client:?}").starts_with("github::Client")
            ),
            "{account}"
        );
    }
}
