//! The kinds an account's files declare, read and changed against Cloudflare, GitHub and Resend
//! served on loopback, each exchange as the provider's REST reference states it: a request the
//! pass repeats, skips or changes fails its mock's expectation. The pass reads each account
//! again before its changes, so a listing is read twice.

use std::collections::BTreeMap;
use std::io;

use secrecy::SecretString;
use serde_json::json;
use wiremock::matchers::{body_json, body_partial_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::fixtures::{answer, ok};
use crate::forge::{self, Forge};
use crate::plan::{Listed, Listing, Subject};
use crate::{Kind, Source, github};

mod google_cloud;
mod memory;
mod r2;

const TOKEN: &str = "provider-test-token";

/// An account: its provider, its name, and its file's parts, joined by lines.
type Written<'a> = (&'a str, &'a str, &'a [&'a str]);

/// The declaration of `accounts`, a Resend domain's file holding its region, as a host states
/// it, managed with the tests' token; an account of `locket` holds records as the locket `dev`
/// states them, in the TOML of [`Records`](crate::dns::Records).
fn declaration(accounts: &[Written<'_>]) -> Declared {
    let (stated, accounts): (Vec<&Written<'_>>, Vec<&Written<'_>>) = accounts
        .iter()
        .partition(|(provider, ..)| *provider == "locket");
    let (domains, sources): (Vec<&Written<'_>>, Vec<&Written<'_>>) = accounts
        .into_iter()
        .partition(|(provider, ..)| *provider == "resend");
    let texts: Vec<(&str, &str, String)> = sources
        .into_iter()
        .map(|&(provider, account, parts)| (provider, account, parts.join("\n")))
        .collect();
    let sources = texts.iter().map(|(provider, account, text)| Source {
        provider,
        account,
        text,
    });
    let mut declaration = Declared::new(sources).expect("the declaration");
    if !stated.is_empty() {
        let text: Vec<&str> = stated
            .iter()
            .flat_map(|(_, _, parts)| *parts)
            .copied()
            .collect();
        let records = toml::from_str(&text.join("\n")).expect("the locket's records");
        declaration = declaration
            .with_requirements(
                &crate::fixtures::dev(),
                &records,
                &BTreeMap::new(),
                &crate::Keys::default(),
            )
            .expect("the locket's records");
    }
    for (_, domain, parts) in domains {
        let region: BTreeMap<String, resend::Region> =
            toml::from_str(&parts.join("\n")).expect("a region");
        let file = resend::Domain {
            region: Some(region["region"]),
            key: resend::Key(SecretString::from(TOKEN)),
        };
        let domain = domain.parse().expect("a domain");
        declaration.with_sender(&domain, file).expect("the domain");
    }
    declaration
}

/// The accounts of `declaration`, against the APIs `server` serves.
fn accounts(declaration: &Declared, server: &MockServer) -> Accounts<'static> {
    let uri = server.uri();
    let token = || SecretString::from(TOKEN);
    let mut clients: BTreeMap<Provider, Clients<'static>> = BTreeMap::new();
    for ((provider, account), file) in &declaration.accounts {
        let client: Box<dyn DynProvider> = match file {
            File::Cloudflare(directory) => {
                let owner = match &declaration.owner {
                    Owner::Locket(id) => Some(id.as_str()),
                    Owner::Absent | Owner::Unevaluated => None,
                };
                directory.client_at(account, token(), owner, &format!("{uri}/cloudflare/"))
            }
            File::Forge(_) => Box::new(github::Client::at(
                account,
                token(),
                &format!("{uri}/github/"),
            )),
            File::Resend(_) => Box::new(resend::Client::at(
                account,
                token(),
                &format!("{uri}/resend/"),
            )),
            File::GoogleCloud(_) => panic!("these tests declare no Google Cloud project"),
        };
        if let Ok(clients) = clients.entry(*provider).or_insert(Ok(BTreeMap::new())) {
            clients.insert(account.clone(), client);
        }
    }
    Accounts {
        clients,
        declaration: declaration.clone(),
    }
}

/// Returns the plan's line of each resource that is not unchanged: `<resource> <word>`.
fn words(plan: &Plan) -> Vec<String> {
    plan.entries()
        .iter()
        .filter(|entry| entry.change != Change::Unchanged)
        .map(|entry| format!("{} {}", entry.resource, entry.word()))
        .collect()
}

/// Runs the pass of `diff`, and returns how it ended with each line it reported: `<resource>
/// <word> <detail>`.
async fn pass(accounts: &Accounts<'_>, plan: &Plan) -> (Result<()>, Vec<String>) {
    let mut lines = Vec::new();
    let passed = accounts
        .pass_with(
            plan,
            |_, _| (),
            |_| (),
            |resource, outcome| {
                lines.push(format!("{resource} {outcome}"));
            },
        )
        .await;
    assert!(!format!("{lines:?}").contains(TOKEN), "{lines:?}");
    (passed, lines)
}

const ZONE: &str = r#"
settings = { ssl = "strict" }
bot-management = { fight_mode = false }
"#;

const MAIL: &str = r#"
[["012.dev"]]
type = "MX"
content = "aspmx.l.google.com"
priority = 1
ttl = 3600

[["012.dev"]]
type = "TXT"
content = '"v=spf1 -all"'
"#;

const SEND: &str = r#"
[["send.012.dev"]]
type = "CNAME"
content = "send.example.net"
"#;

/// The comment that marks a record as stated by the locket `dev`.
fn mark() -> String {
    format!("locket {}", crate::fixtures::dev().id)
}

// A zone's records, settings and bot management: a record whose TTL differs is updated; a CNAME
// held in another case with a trailing dot agrees with its declaration; a missing record is
// created; a setting and the bot management are set; an undeclared record is deleted.
#[tokio::test(flavor = "multi_thread")]
async fn a_zone_is_brought_to_its_declaration() {
    let declaration = declaration(&[
        ("cloudflare", "012.dev", &[ZONE]),
        ("locket", "012.dev", &[MAIL, SEND]),
    ]);
    let server = MockServer::start().await;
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
                { "id": "mx-1", "type": "MX", "name": "012.dev",
                  "content": "aspmx.l.google.com", "priority": 1, "ttl": 300,
                  "proxied": false, "comment": mark() },
                { "id": "cname-1", "type": "CNAME", "name": "send.012.dev",
                  "content": "Send.Example.NET.", "ttl": 1, "proxied": false,
                  "comment": mark() },
                { "id": "old-1", "type": "TXT", "name": "old.012.dev", "content": "\"stale\"",
                  "ttl": 1, "proxied": false },
            ],
            "result_info": { "page": 1, "per_page": 100, "count": 3, "total_count": 3 },
        })))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/cloudflare/zones/zone-1/settings"))
        .respond_with(answer(json!([
            { "id": "ssl", "value": "full", "editable": true },
            { "id": "tls_1_3", "value": "on", "editable": true },
        ])))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/cloudflare/zones/zone-1/bot_management"))
        .respond_with(answer(json!({ "fight_mode": true, "enable_js": false })))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/cloudflare/zones/zone-1/dns_records/mx-1"))
        .respond_with(answer(json!({
            "id": "mx-1", "type": "MX", "name": "012.dev", "content": "aspmx.l.google.com",
            "priority": 1, "ttl": 300, "proxied": false, "comment": mark(),
        })))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/cloudflare/zones/zone-1/dns_records/mx-1"))
        .and(body_partial_json(json!({ "ttl": 3600, "priority": 1 })))
        .respond_with(answer(json!({
            "id": "mx-1", "type": "MX", "name": "012.dev", "content": "aspmx.l.google.com",
            "priority": 1, "ttl": 3600, "proxied": false, "comment": mark(),
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/cloudflare/zones/zone-1/dns_records"))
        .and(body_json(json!({
            "type": "TXT", "name": "012.dev", "content": "\"v=spf1 -all\"", "ttl": 1,
            "proxied": false, "comment": mark(),
        })))
        .respond_with(answer(json!({
            "id": "txt-1", "type": "TXT", "name": "012.dev", "content": "\"v=spf1 -all\"",
            "ttl": 1, "proxied": false, "comment": mark(),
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
        .respond_with(answer(json!({ "fight_mode": false, "enable_js": false })))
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
    let plan = accounts.plan().await;
    assert_eq!(
        words(&plan),
        [
            "cloudflare/012.dev/dns_record/MX/012.dev changes",
            "cloudflare/012.dev/dns_record/TXT/012.dev new",
            "cloudflare/012.dev/setting/ssl changes",
            "cloudflare/012.dev/bot_management changes",
            "cloudflare/012.dev/dns_record/TXT/old.012.dev removed",
        ]
    );
    let removed = plan.entries().last().expect("the undeclared record");
    assert_eq!(
        removed.detail(),
        "content: \"stale\", proxied: false, ttl: 1"
    );
    let (passed, lines) = pass(&accounts, &plan).await;
    passed.expect("the pass");
    let created = format!(
        "cloudflare/012.dev/dns_record/TXT/012.dev created comment: {}, content: \"v=spf1 \
         -all\", proxied: false, ttl: 1",
        mark()
    );
    let expected = [
        "cloudflare/012.dev/dns_record/MX/012.dev updated ttl: 3600",
        &created,
        "cloudflare/012.dev/setting/ssl updated value: strict",
        "cloudflare/012.dev/bot_management updated fight_mode: false",
        "cloudflare/012.dev/dns_record/TXT/old.012.dev deleted old-1",
    ];
    assert_eq!(lines, expected);
}

// A setting the zone does not hold cannot be created: its step fails.
#[test]
fn a_setting_the_zone_lacks_fails() {
    let declaration = declaration(&[(
        "cloudflare",
        "012.dev",
        &["settings = { no_such_setting = \"on\" }"],
    )]);
    let accounts = BTreeMap::from([(String::from("012.dev"), Ok(Listing::default()))]);
    let held = Held::from([(Provider::Cloudflare, Ok(accounts))]);
    let plan = Plan::new(declaration.resources(), &held);
    let entries = plan.entries();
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
[repositories.notes]
description = "Notes"

[repositories.notes.deploy-keys."read"]
key = "ssh-ed25519 BBBB"
read_only = true
"#;

/// The organization `012-dev` with the repositories `website` and `fresh`, and the user
/// `someone` with `notes`.
const OWNERS: [Written<'static>; 2] = [
    (
        "github",
        "012-dev",
        &[
            ORGANIZATION,
            "[repositories.website]\ndescription = \"012.dev\"",
            "[repositories.fresh]",
        ],
    ),
    ("github", "someone", &[NOTES]),
];

// An organization and a user: the organization's settings are set where they differ; a
// membership raised to admin is set and a deploy key whose key differs is replaced; a missing
// repository is created private, then given its fields; the user's undeclared repository is
// archived.
#[tokio::test(flavor = "multi_thread")]
async fn owners_are_brought_to_their_declaration() {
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
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/github/orgs/012-dev"))
        .respond_with(ok(json!({
            "login": "012-dev", "id": 7, "name": "012", "blog": "old.example",
            "billing_email": "billing@example.org",
        })))
        .expect(2)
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
            .expect(2)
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
        .expect(2)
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
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/github/repos/someone/notes/keys"))
        .respond_with(ok(json!([{
            "id": 41, "title": "read", "key": "ssh-ed25519 AAAA", "read_only": true,
            "verified": true, "url": "https://api.github.com/repos/someone/notes/keys/41",
            "created_at": "2026-01-01T00:00:00Z",
        }])))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/github/orgs/012-dev"))
        .and(body_json(json!({ "blog": "012.dev" })))
        .respond_with(ok(json!({
            "login": "012-dev", "id": 7, "name": "012", "blog": "012.dev",
            "billing_email": "billing@example.org",
        })))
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
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 22, "name": "fresh", "url": "https://api.github.com/repos/012-dev/fresh",
        })))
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
    Mock::given(method("GET"))
        .and(path("/github/repos/012-dev/fresh"))
        .respond_with(ok(json!({
            "id": 22, "name": "fresh", "visibility": "private", "archived": false,
        })))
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
            "verified": true, "url": "https://api.github.com/repos/someone/notes/keys/42",
            "created_at": "2026-01-01T00:00:00Z",
        })))
        .expect(1)
        .mount(&server)
        .await;
    let archived = json!({
        "id": 32, "name": "other", "owner": { "login": "someone" }, "description": null,
        "visibility": "public", "archived": true,
    });
    Mock::given(method("PATCH"))
        .and(path("/github/repos/someone/other"))
        .and(body_json(json!({ "archived": true })))
        .respond_with(ok(archived.clone()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/github/repos/someone/other"))
        .respond_with(ok(archived))
        .mount(&server)
        .await;

    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    assert_eq!(
        words(&plan),
        [
            "github/012-dev/organization changes",
            "github/012-dev/membership/someone changes",
            "github/012-dev/repository/fresh new",
            "github/someone/deploy_key/notes/read changes",
            "github/someone/repository/other removed",
        ]
    );
    let mut lines = Vec::new();
    accounts
        .pass_with(
            &plan,
            |_, _| (),
            |_| (),
            |resource, outcome| {
                let Outcome::Made(word, _) = outcome else {
                    panic!("made: {resource} {outcome}");
                };
                lines.push(format!("{resource} {word}"));
            },
        )
        .await
        .expect("the pass");
    assert_eq!(
        lines,
        [
            "github/012-dev/organization updated",
            "github/012-dev/membership/someone updated",
            "github/012-dev/repository/fresh created",
            "github/someone/deploy_key/notes/read deleted",
            "github/someone/deploy_key/notes/read created",
            "github/someone/repository/other archived",
        ]
    );
}

// A user other than the token's lists no private repositories: the account fails to read, and
// the plan holds it unread.
#[tokio::test(flavor = "multi_thread")]
async fn a_user_other_than_the_tokens_fails_the_read() {
    let server = MockServer::start().await;
    let declaration = declaration(&[("github", "someone-else", &["[repositories.notes]"])]);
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
    let plan = accounts(&declaration, &server).plan().await;
    assert!(plan.entries().is_empty());
    let [(subject, failure)] = plan.unread() else {
        panic!("one account unread: {:?}", plan.unread());
    };
    assert_eq!(
        *subject,
        Subject::Account(Provider::Forge(Forge::Github), String::from("someone-else"))
    );
    assert!(
        failure.message().contains("the token of `someone`"),
        "{failure:?}"
    );
}

/// Mounts on `server` an organization `012-dev` with no members and the repository `old`, held as
/// 23 and archived as `archived` says, which the PATCH that archives it answers `archives` times.
async fn undeclared_repository(server: &MockServer, archived: bool, archives: u64) {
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
            "id": 23, "name": "old", "owner": { "login": "012-dev" }, "archived": archived,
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
    Mock::given(method("GET"))
        .and(path("/github/repos/012-dev/old"))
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

// An undeclared repository is archived and never deleted; one already archived is unchanged.
#[tokio::test(flavor = "multi_thread")]
async fn an_undeclared_repository_is_archived_and_never_deleted() {
    let declaration = declaration(&[("github", "012-dev", &[])]);
    let repository = Resource {
        account: String::from("012-dev"),
        kind: Kind::Forge(forge::Kind::Repository { name: "old".into() }),
    };
    let server = MockServer::start().await;
    undeclared_repository(&server, false, 1).await;
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    let entries = plan.entries();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].resource, repository);
    assert_eq!(entries[0].word(), "removed");
    assert_eq!(
        entries[0].detail(),
        "archived: false, description: ; archive"
    );
    let (passed, recorded) = pass(&accounts, &plan).await;
    passed.expect("the pass");
    assert_eq!(recorded, ["github/012-dev/repository/old archived 23"]);

    let server = MockServer::start().await;
    undeclared_repository(&server, true, 0).await;
    let plan = self::accounts(&declaration, &server).plan().await;
    assert!(words(&plan).is_empty(), "{:?}", words(&plan));
}

// An account reads its own domain from one list and one single read: held as declared, it is
// unchanged, and another domain the token reaches is not read or planned.
#[tokio::test(flavor = "multi_thread")]
async fn an_account_reads_its_own_domain_alone() {
    let server = MockServer::start().await;
    let declaration = declaration(&[("resend", "012.dev", &["region = \"us-east-1\""])]);
    Mock::given(method("GET"))
        .and(path("/resend/domains"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list", "has_more": false,
            "data": [
                { "id": "d-1", "name": "012.dev", "status": "verified", "region": "us-east-1",
                  "created_at": "2026-01-01T00:00:00.000Z" },
                { "id": "d-3", "name": "other.dev", "status": "verified", "region": "us-east-1",
                  "created_at": "2026-01-01T00:00:00.000Z" },
            ],
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/resend/domains/d-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "domain", "id": "d-1", "name": "012.dev", "status": "verified",
            "region": "us-east-1", "created_at": "2026-01-01T00:00:00.000Z", "records": [],
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/resend/domains/d-3"))
        .respond_with(ResponseTemplate::new(404))
        .expect(0)
        .mount(&server)
        .await;
    let plan = accounts(&declaration, &server).plan().await;
    assert_eq!(plan.entries().len(), 1);
    assert!(words(&plan).is_empty());
}

// A declaration of no account reads nothing and plans nothing.
#[tokio::test(flavor = "multi_thread")]
async fn an_empty_declaration_plans_nothing_and_calls_no_provider() {
    let server = MockServer::start().await;
    let declaration = declaration(&[]);
    let accounts = accounts(&declaration, &server);
    let held = accounts.read(|_, _| ()).await;
    assert!(held.is_empty(), "{held:?}");
    assert_eq!(accounts.plan().await, Plan::default());
    let requests = server.received_requests().await.expect("requests recorded");
    assert!(requests.is_empty(), "{requests:?}");
}

/// The domains `012.dev` and `mail.012.dev`, each an account.
const DOMAINS: [Written<'static>; 2] = [
    ("resend", "012.dev", &["region = \"ap-northeast-1\""]),
    ("resend", "mail.012.dev", &["region = \"us-east-1\""]),
];

/// Mounts on `server` Resend's list of domains and the single read of its domain: `012.dev` held
/// as `d-1` in `us-east-1`, pending.
async fn domains(server: &MockServer) {
    let domain = json!({
        "id": "d-1", "name": "012.dev", "status": "pending", "region": "us-east-1",
        "created_at": "2026-01-01T00:00:00.000Z",
    });
    Mock::given(method("GET"))
        .and(path("/resend/domains"))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list", "has_more": false, "data": [domain],
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/resend/domains/d-1"))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "domain", "id": "d-1", "name": "012.dev", "status": "pending",
            "region": "us-east-1", "created_at": "2026-01-01T00:00:00.000Z", "records": [],
        })))
        .mount(server)
        .await;
}

/// Mounts on `server` the creation of `domain` in `region` as `id`, and its verification.
async fn created(server: &MockServer, domain: &str, region: &str, id: &str) {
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
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/resend/domains/{id}/verify")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "domain", "id": id,
        })))
        .expect(1)
        .mount(server)
        .await;
}

// Each account is held as being read while it is read, at plan time and again in the pass, and
// each change is held as being made while it is made, in the order of the pass's lines.
#[tokio::test(flavor = "multi_thread")]
async fn reads_and_changes_are_held_while_they_are_made() {
    let declaration = declaration(&DOMAINS);
    let server = MockServer::start().await;
    domains(&server).await;
    Mock::given(method("DELETE"))
        .and(path("/resend/domains/d-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "domain", "id": "d-1", "deleted": true,
        })))
        .mount(&server)
        .await;
    created(&server, "012.dev", "ap-northeast-1", "d-2").await;
    created(&server, "mail.012.dev", "us-east-1", "d-3").await;
    let accounts = accounts(&declaration, &server);
    let read = std::sync::Mutex::new(Vec::new());
    let reading = |provider: Provider, account: &str| {
        read.lock()
            .expect("a lock")
            .push(format!("{provider}/{account}"));
    };
    let plan = accounts.plan_with(reading).await;
    let mut planned = read.lock().expect("a lock").clone();
    planned.sort();
    assert_eq!(planned, ["resend/012.dev", "resend/mail.012.dev"]);

    let made = std::sync::Mutex::new(Vec::new());
    accounts
        .pass_with(
            &plan,
            reading,
            |entry| {
                made.lock()
                    .expect("a lock")
                    .push(entry.resource.to_string())
            },
            |_, _| (),
        )
        .await
        .expect("the pass");
    assert_eq!(read.lock().expect("a lock").len(), 4);
    assert_eq!(
        *made.lock().expect("a lock"),
        ["resend/012.dev/domain", "resend/mail.012.dev/domain"]
    );
}

// A domain held in another region is replaced: deleted, then created in its own with a new DKIM
// key; a missing domain is created.
#[tokio::test(flavor = "multi_thread")]
async fn a_domain_in_another_region_is_replaced() {
    let declaration = declaration(&DOMAINS);
    let server = MockServer::start().await;
    domains(&server).await;
    Mock::given(method("DELETE"))
        .and(path("/resend/domains/d-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "domain", "id": "d-1", "deleted": true,
        })))
        .expect(1)
        .mount(&server)
        .await;
    created(&server, "012.dev", "ap-northeast-1", "d-2").await;
    created(&server, "mail.012.dev", "us-east-1", "d-3").await;
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    let entries = plan.entries();
    assert_eq!(entries[0].word(), "changes");
    assert_eq!(
        entries[0].detail(),
        "region: us-east-1 -> ap-northeast-1, status: pending -> verified; replace with a new DKIM key"
    );
    let (passed, lines) = pass(&accounts, &plan).await;
    passed.expect("the pass");
    assert_eq!(
        lines,
        [
            "resend/012.dev/domain deleted d-1",
            "resend/012.dev/domain created region: ap-northeast-1, status: verified",
            "resend/mail.012.dev/domain created region: us-east-1, status: verified",
        ]
    );
}

// A field whose change destroys or discloses something, a repository's visibility, is set with the
// other fields that differ, each in its own request.
#[tokio::test(flavor = "multi_thread")]
async fn a_visibility_is_set_with_the_other_fields() {
    let declaration = declaration(&[(
        "github",
        "012-dev",
        &[
            "[repository]\nvisibility = \"private\"",
            "[repositories.website]\ndescription = \"012.dev\"",
        ],
    )]);
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/github/users/012-dev"))
        .respond_with(ok(
            json!({ "login": "012-dev", "id": 7, "type": "Organization" }),
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/github/orgs/012-dev"))
        .respond_with(ok(json!({ "login": "012-dev", "id": 7 })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/github/orgs/012-dev/members"))
        .respond_with(ok(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/github/orgs/012-dev/repos"))
        .respond_with(ok(json!([{
            "id": 21, "name": "website", "owner": { "login": "012-dev" },
            "description": "old", "visibility": "public", "archived": false,
        }])))
        .mount(&server)
        .await;
    for body in [
        json!({ "description": "012.dev" }),
        json!({ "visibility": "private" }),
    ] {
        Mock::given(method("PATCH"))
            .and(path("/github/repos/012-dev/website"))
            .and(body_json(body))
            .respond_with(ok(json!({ "id": 21 })))
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/github/repos/012-dev/website"))
        .respond_with(ok(json!({
            "id": 21, "name": "website", "description": "012.dev", "visibility": "private",
            "archived": false,
        })))
        .expect(1)
        .mount(&server)
        .await;
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    let (passed, lines) = pass(&accounts, &plan).await;
    passed.expect("the pass");
    assert_eq!(
        lines,
        ["github/012-dev/repository/website updated description: 012.dev, visibility: private"]
    );
}

// Two statements of one object are refused: one record stated twice, or one record stated
// twice in two notations of its content, which name one object as the plan matches it.
#[test]
fn one_object_declared_twice_is_refused() {
    let record = json!({ "type": "A", "content": "203.0.113.7" });
    let short = json!({ "type": "AAAA", "content": "2001:db8::1" });
    let long = json!({ "type": "AAAA", "content": "2001:0db8:0000:0000:0000:0000:0000:0001" });
    let zone = || {
        Declared::new([Source {
            provider: "cloudflare",
            account: "012.dev",
            text: "",
        }])
        .expect("the zone")
    };
    for records in [[record.clone(), record], [long, short]] {
        let stated = serde_json::from_value(json!({ "v6.012.dev": records })).expect("records");
        let refused = zone()
            .with_requirements(
                &crate::fixtures::dev(),
                &stated,
                &BTreeMap::new(),
                &crate::Keys::default(),
            )
            .expect_err("one record twice");
        assert!(
            refused.to_string().contains("declares it twice"),
            "{refused}"
        );
    }
}

// Every account of a provider opens with the provider's one token, asked for once: opened, each
// account holds a client; failed, the provider holds why once, and the plan names it once.
#[tokio::test(flavor = "multi_thread")]
async fn every_account_of_a_provider_opens_with_its_providers_token() {
    let declaration = declaration(&OWNERS);
    let mut asked = Vec::new();
    let missing = declaration.open(
        |provider| {
            asked.push(provider);
            Err(io::Error::other(format!("no {provider} token")))
        },
        None,
    );
    assert_eq!(asked, [Provider::Forge(Forge::Github)]);
    let plan = missing.plan().await;
    assert!(plan.entries().is_empty());
    assert_eq!(
        plan.unread(),
        [(
            Subject::Provider(Provider::Forge(Forge::Github)),
            Failure::Refused(String::from("no github token"))
        )]
    );

    let opened = declaration.open(|_| Ok::<_, io::Error>(SecretString::from(TOKEN)), None);
    for account in ["012-dev", "someone"] {
        let resource = Resource {
            account: String::from(account),
            kind: Kind::Forge(forge::Kind::Organization),
        };
        let client = opened.client(&resource).expect("a client");
        assert!(
            format!("{client:?}").starts_with("github::Client"),
            "{account}"
        );
    }
}

// What a pass lists: a held resource of a kind the provider creates on request is removed
// where no declaration names it, and one of a kind that exists with its parent is not planned.
#[test]
fn only_a_kind_created_on_request_is_removed() {
    let listed = |kind: Kind| Listed {
        kind,
        id: String::from("1"),
        fields: BTreeMap::new(),
    };
    let accounts = BTreeMap::from([(
        String::from("012-dev"),
        Ok(vec![
            listed(Kind::Forge(forge::Kind::Organization)),
            listed(Kind::Forge(forge::Kind::Membership {
                user: "someone".into(),
            })),
        ]
        .into()),
    )]);
    let held = Held::from([(Provider::Forge(Forge::Github), Ok(accounts))]);
    let plan = Plan::new(
        declaration(&[("github", "012-dev", &[])]).resources(),
        &held,
    );
    assert_eq!(words(&plan), ["github/012-dev/membership/someone removed"]);
}

const DMARC: &str = r#"
[["_dmarc.012.dev"]]
type = "TXT"
content = "v=DMARC1; p=quarantine"
"#;

// A call that outlasts its time limit fails with its outcome unknown.
#[tokio::test(start_paused = true)]
async fn a_call_past_its_time_limit_is_unknown() {
    let outcome: Call<()> = bounded(LIMIT, std::future::pending()).await;
    assert_eq!(
        outcome,
        Err(Failure::Unknown(String::from("timed out after 5m")))
    );
}

/// Mounts on `server` the organization `012-dev` with no member, no repository and none of the
/// memberships the declaration names.
async fn empty_organization(server: &MockServer) {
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
    for list in ["members", "repos"] {
        Mock::given(method("GET"))
            .and(path(format!("/github/orgs/012-dev/{list}")))
            .respond_with(ok(json!([])))
            .mount(server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/github/orgs/012-dev/memberships/owner"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({ "message": "Not Found" })))
        .mount(server)
        .await;
}

// A membership created as `admin`, which grants ownership of the organization, is created.
#[tokio::test(flavor = "multi_thread")]
async fn a_membership_created_as_admin_is_made() {
    let declaration = declaration(&[("github", "012-dev", &["[members.owner]\nrole = \"admin\""])]);
    let server = MockServer::start().await;
    empty_organization(&server).await;
    Mock::given(method("PUT"))
        .and(path("/github/orgs/012-dev/memberships/owner"))
        .and(body_json(json!({ "role": "admin" })))
        .respond_with(ok(json!({ "state": "pending", "role": "admin" })))
        .expect(1)
        .mount(&server)
        .await;
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    let (passed, lines) = pass(&accounts, &plan).await;
    passed.expect("the pass");
    assert_eq!(
        lines,
        ["github/012-dev/membership/owner created role: admin"]
    );
}
