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
use crate::plan::{Listed, Listing};
use crate::{Kind, Source};

mod google_cloud;
mod r2;

const TOKEN: &str = "provider-test-token";

/// An account: its provider, its name, its `default.toml`, and its other files, each by name.
type Files = (
    &'static str,
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
);

/// The declaration of `accounts`.
fn declaration(accounts: &[Files]) -> Declaration {
    let sources = accounts
        .iter()
        .map(|&(provider, account, default, files)| Source {
            provider,
            account,
            default,
            files: files.iter().copied().collect(),
        });
    Declaration::new(sources).expect("the declaration")
}

/// The accounts of `declaration`, against the APIs `server` serves.
fn accounts(declaration: &Declaration, server: &MockServer) -> Accounts<'static> {
    let uri = server.uri();
    let token = || SecretString::from(TOKEN);
    let mut clients: BTreeMap<Provider, Clients<'static>> = BTreeMap::new();
    for ((provider, account), file) in &declaration.accounts {
        let client: Box<dyn DynProvider> = match file {
            File::Cloudflare(directory) => {
                directory.client_at(account, token(), &format!("{uri}/cloudflare/"))
            }
            File::Github(_) => Box::new(github::Client::at(
                account,
                token(),
                &format!("{uri}/github/"),
            )),
            File::Resend(_) => Box::new(resend::Client::at(
                account,
                token(),
                &format!("{uri}/resend/"),
            )),
            File::GoogleWorkspace(_) => panic!("these tests declare no Google Workspace account"),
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

/// Runs the pass of `plan`, agreeing to every question it asks when `agree` holds and to none
/// otherwise, and returns how it ended with each line it reported: `<resource> <word> <detail>`.
async fn pass(accounts: &Accounts<'_>, plan: &Plan, agree: bool) -> (Result<()>, Vec<String>) {
    let agreed = plan
        .questions()
        .filter(|_| agree)
        .map(|question| question.resource().clone())
        .collect();
    let mut lines = Vec::new();
    let passed = accounts
        .pass(plan, &agreed, |resource, word, detail| {
            lines.push(format!("{resource} {word} {detail}"));
        })
        .await;
    assert!(!format!("{lines:?}").contains(TOKEN), "{lines:?}");
    (passed, lines)
}

/// A Cloudflare answer holding `result`.
fn answer(result: serde_json::Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "success": true, "errors": [], "messages": [], "result": result,
    }))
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

// A zone's records, settings and bot management: a record whose TTL differs is updated; a CNAME
// held in another case with a trailing dot agrees with its declaration; a missing record is
// created; a setting and the bot management are set; an undeclared record is listed with what it
// holds, deleted when agreed to and left alone otherwise.
#[tokio::test(flavor = "multi_thread")]
async fn a_zone_is_brought_to_its_declaration() {
    let declaration = declaration(&[(
        "cloudflare",
        "012.dev",
        ZONE,
        &[("mail", MAIL), ("send", SEND)],
    )]);
    for agree in [true, false] {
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
                      "proxied": false },
                    { "id": "cname-1", "type": "CNAME", "name": "send.012.dev",
                      "content": "Send.Example.NET.", "ttl": 1, "proxied": false },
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
                "priority": 1, "ttl": 300, "proxied": false,
            })))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/cloudflare/zones/zone-1/dns_records/mx-1"))
            .and(body_partial_json(json!({ "ttl": 3600, "priority": 1 })))
            .respond_with(answer(json!({
                "id": "mx-1", "type": "MX", "name": "012.dev", "content": "aspmx.l.google.com",
                "priority": 1, "ttl": 3600, "proxied": false,
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/cloudflare/zones/zone-1/dns_records"))
            .and(body_json(json!({
                "type": "TXT", "name": "012.dev", "content": "\"v=spf1 -all\"", "ttl": 1,
                "proxied": false,
            })))
            .respond_with(answer(json!({
                "id": "txt-1", "type": "TXT", "name": "012.dev", "content": "\"v=spf1 -all\"",
                "ttl": 1, "proxied": false,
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
            .expect(u64::from(agree))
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
                "cloudflare/012.dev/dns_record/TXT/old.012.dev undeclared",
            ]
        );
        let undeclared = plan.entries().last().expect("the undeclared record");
        assert_eq!(
            undeclared.detail(),
            "content: \"stale\", proxied: false, ttl: 1"
        );
        let (passed, lines) = pass(&accounts, &plan, agree).await;
        passed.expect("the pass");
        let mut expected = vec![
            "cloudflare/012.dev/dns_record/MX/012.dev updated ttl: 3600",
            "cloudflare/012.dev/dns_record/TXT/012.dev created content: \"v=spf1 -all\", proxied: \
             false, ttl: 1",
            "cloudflare/012.dev/setting/ssl updated value: strict",
            "cloudflare/012.dev/bot_management updated fight_mode: false",
        ];
        if agree {
            expected.push("cloudflare/012.dev/dns_record/TXT/old.012.dev deleted old-1");
        }
        assert_eq!(lines, expected);
    }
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

// An organization and a user: the organization's settings are set where they differ; a
// membership raised to admin and a deploy key whose key differs are changed once agreed to; a
// missing repository is created private, then given its fields; the user's undeclared
// repository is listed and left alone.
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

    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    assert_eq!(
        words(&plan),
        [
            "github/012-dev/organization changes",
            "github/012-dev/membership/someone changes",
            "github/012-dev/repository/fresh new",
            "github/someone/deploy_key/notes/read changes",
            "github/someone/repository/other undeclared",
        ]
    );
    let questions: Vec<String> = plan
        .questions()
        .map(|question| question.to_string())
        .collect();
    assert_eq!(
        questions,
        [
            "change github/012-dev/membership/someone",
            "replace github/someone/deploy_key/notes/read",
            "archive github/someone/repository/other",
        ]
    );
    let agreed: BTreeSet<Resource> = plan
        .questions()
        .take(2)
        .map(|question| question.resource().clone())
        .collect();
    let mut lines = Vec::new();
    accounts
        .pass(&plan, &agreed, |resource, word, _| {
            lines.push(format!("{resource} {word}"));
        })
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
        ]
    );
}

// A user other than the token's lists no private repositories: the account fails to read, and
// the plan holds it unread.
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
    let plan = accounts(&declaration, &server).plan().await;
    assert!(plan.entries().is_empty());
    let [(subject, failure)] = plan.unread() else {
        panic!("one account unread: {:?}", plan.unread());
    };
    assert_eq!(subject, "github/someone-else");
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

// An undeclared repository asks `archive`: agreed to, it is archived and never deleted; not
// agreed to, nothing is called. One already archived asks nothing.
#[tokio::test(flavor = "multi_thread")]
async fn an_undeclared_repository_is_archived_when_agreed_and_never_deleted() {
    let declaration = declaration(&[("github", "012-dev", "", &[])]);
    let repository = Resource {
        account: String::from("012-dev"),
        kind: Kind::Github(github::Kind::Repository { name: "old".into() }),
    };
    for (agree, archives, lines) in [
        (true, 1, &["github/012-dev/repository/old archived 23"][..]),
        (false, 0, &[][..]),
    ] {
        let server = MockServer::start().await;
        undeclared_repository(&server, false, archives).await;
        let accounts = accounts(&declaration, &server);
        let plan = accounts.plan().await;
        let entries = plan.entries();
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert_eq!(entries[0].resource, repository);
        assert_eq!(entries[0].word(), "undeclared");
        let questions: Vec<_> = plan.questions().collect();
        assert_eq!(
            questions
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            [format!("archive {repository}")]
        );
        assert_eq!(
            questions[0].detail(),
            "archives the repository; GitHub keeps it"
        );
        let (passed, recorded) = pass(&accounts, &plan, agree).await;
        passed.expect("the pass");
        assert_eq!(recorded, lines);
    }
    let server = MockServer::start().await;
    undeclared_repository(&server, true, 0).await;
    let plan = accounts(&declaration, &server).plan().await;
    assert_eq!(words(&plan), ["github/012-dev/repository/old undeclared"]);
    assert_eq!(plan.questions().count(), 0);
}

// GitHub's client refuses to delete a repository whatever asks it.
#[tokio::test(flavor = "multi_thread")]
async fn githubs_client_deletes_no_repository() {
    let declaration = declaration(&[("github", "012-dev", "", &[])]);
    let server = MockServer::start().await;
    undeclared_repository(&server, false, 0).await;
    let accounts = accounts(&declaration, &server);
    let repository = Resource {
        account: String::from("012-dev"),
        kind: Kind::Github(github::Kind::Repository { name: "old".into() }),
    };
    let refused = accounts
        .client(&repository)
        .expect("a GitHub client")
        .delete(&repository.kind, "23")
        .await
        .expect_err("refused");
    assert!(
        refused.message().contains("cannot delete a repository"),
        "{refused:?}"
    );
}

// An account reads its own domain from one list and one single read: held as declared, it is
// unchanged, and another domain the token reaches is not read or planned.
#[tokio::test(flavor = "multi_thread")]
async fn an_account_reads_its_own_domain_alone() {
    let server = MockServer::start().await;
    let declaration = declaration(&[("resend", "012.dev", "region = \"us-east-1\"", &[])]);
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
const DOMAINS: [Files; 2] = [
    ("resend", "012.dev", "region = \"ap-northeast-1\"", &[]),
    ("resend", "mail.012.dev", "region = \"us-east-1\"", &[]),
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

    let agreed = plan
        .questions()
        .map(|question| question.resource().clone())
        .collect();
    let made = std::sync::Mutex::new(Vec::new());
    accounts
        .pass_with(
            &plan,
            &agreed,
            reading,
            |entry| {
                made.lock()
                    .expect("a lock")
                    .push(entry.resource.to_string())
            },
            |_, _, _| (),
        )
        .await
        .expect("the pass");
    assert_eq!(read.lock().expect("a lock").len(), 4);
    assert_eq!(
        *made.lock().expect("a lock"),
        ["resend/012.dev/domain", "resend/mail.012.dev/domain"]
    );
}

// A domain held in another region is replaced once agreed to: deleted, then created in its own
// with a new DKIM key; a missing domain is created. Not agreed to, the domain is left as held
// and the missing domain is still created.
#[tokio::test(flavor = "multi_thread")]
async fn a_domain_in_another_region_is_replaced_only_when_agreed() {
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
        "region: us-east-1 -> ap-northeast-1, status: pending -> verified; deletes it, then \
         creates it with a new DKIM key; declare its DNS records again"
    );
    let (passed, lines) = pass(&accounts, &plan, true).await;
    passed.expect("the pass");
    assert_eq!(
        lines,
        [
            "resend/012.dev/domain deleted d-1",
            "resend/012.dev/domain created region: ap-northeast-1, status: verified",
            "resend/mail.012.dev/domain created region: us-east-1, status: verified",
        ]
    );

    let declined = MockServer::start().await;
    domains(&declined).await;
    created(&declined, "mail.012.dev", "us-east-1", "d-3").await;
    let accounts = self::accounts(&declaration, &declined);
    let plan = accounts.plan().await;
    let (passed, lines) = pass(&accounts, &plan, false).await;
    passed.expect("the pass");
    assert_eq!(
        lines,
        [
            "resend/012.dev/domain left as held: region: us-east-1 -> ap-northeast-1, status: \
             pending -> verified",
            "resend/mail.012.dev/domain created region: us-east-1, status: verified",
        ]
    );
}

// Each account's changes are its own: a change that fails stops its account at its step, and a
// kind whose plan holds a failure makes no change in its account; the other accounts' changes
// are made.
#[tokio::test(flavor = "multi_thread")]
async fn a_failure_stops_its_own_account_alone() {
    let declaration = declaration(&[
        DOMAINS[0],
        DOMAINS[1],
        (
            "cloudflare",
            "012.dev",
            "settings = { no_such_setting = \"on\" }",
            &[],
        ),
    ]);
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/resend/domains"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list", "has_more": false, "data": [],
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/resend/domains"))
        .and(body_partial_json(json!({ "name": "012.dev" })))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "statusCode": 403, "name": "restricted_api_key", "message": "restricted",
        })))
        .expect(1)
        .mount(&server)
        .await;
    created(&server, "mail.012.dev", "us-east-1", "d-3").await;
    Mock::given(method("GET"))
        .and(path("/cloudflare/zones"))
        .respond_with(answer(json!([{ "id": "zone-1", "name": "012.dev" }])))
        .mount(&server)
        .await;
    for list in ["dns_records", "settings"] {
        Mock::given(method("GET"))
            .and(path(format!("/cloudflare/zones/zone-1/{list}")))
            .respond_with(answer(json!([])))
            .mount(&server)
            .await;
    }
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    let (passed, lines) = pass(&accounts, &plan, true).await;
    assert_eq!(
        passed.expect_err("stopped").to_string(),
        "stopped: cloudflare/012.dev at cloudflare setting: plan failed; \
         resend/012.dev failed at resend domain"
    );
    assert_eq!(
        lines,
        [
            "resend/012.dev/domain failed refused: 403: restricted",
            "resend/mail.012.dev/domain created region: us-east-1, status: verified",
        ]
    );
}

// A field whose change destroys or discloses something is set only once agreed to, with the
// other fields that differ; not agreed to, the resource is left as held, every field of it, and
// the pass says so.
#[tokio::test(flavor = "multi_thread")]
async fn an_asked_field_is_set_only_when_agreed() {
    let declaration = declaration(&[(
        "github",
        "012-dev",
        "[repository]\nvisibility = \"private\"",
        &[("website", "description = \"012.dev\"")],
    )]);
    for agree in [false, true] {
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
                .expect(u64::from(agree))
                .mount(&server)
                .await;
        }
        Mock::given(method("GET"))
            .and(path("/github/repos/012-dev/website"))
            .respond_with(ok(json!({
                "id": 21, "name": "website", "description": "012.dev", "visibility": "private",
                "archived": false,
            })))
            .expect(u64::from(agree))
            .mount(&server)
            .await;
        let accounts = accounts(&declaration, &server);
        let plan = accounts.plan().await;
        let questions: Vec<String> = plan
            .questions()
            .map(|question| question.to_string())
            .collect();
        assert_eq!(questions, ["change github/012-dev/repository/website"]);
        let (passed, lines) = pass(&accounts, &plan, agree).await;
        passed.expect("the pass");
        let line = if agree {
            "updated description: 012.dev, visibility: private"
        } else {
            "left as held: description: old -> 012.dev, visibility: public -> private"
        };
        assert_eq!(lines, [format!("github/012-dev/repository/website {line}")]);
    }
}

// Two declarations of one object are refused: one record declared twice, or one record declared
// twice in two notations of its content, which name one object as the plan matches it.
#[test]
fn one_object_declared_twice_is_refused() {
    let record = "[[records]]\ntype = \"A\"\nname = \"cloud.012.dev\"\ncontent = \
                  \"203.0.113.7\"";
    let short = "[[records]]\ntype = \"AAAA\"\nname = \"v6.012.dev\"\ncontent = \"2001:db8::1\"";
    let long = "[[records]]\ntype = \"AAAA\"\nname = \"v6.012.dev\"\ncontent = \
                \"2001:0db8:0000:0000:0000:0000:0000:0001\"";
    for files in [
        [("mail", record), ("web", record)],
        [("long", long), ("short", short)],
    ] {
        let refused = Declaration::new([Source {
            provider: "cloudflare",
            account: "012.dev",
            default: "",
            files: BTreeMap::from(files),
        }])
        .expect_err("one record twice");
        assert!(refused.to_string().contains("name one object"), "{refused}");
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
        &(),
    );
    assert_eq!(asked, [Provider::Github]);
    let plan = missing.plan().await;
    assert!(plan.entries().is_empty());
    assert_eq!(
        plan.unread(),
        [(
            String::from("github"),
            Failure::Refused(String::from("no github token"))
        )]
    );

    let opened = declaration.open(|_| Ok::<_, io::Error>(SecretString::from(TOKEN)), &());
    for account in ["012-dev", "someone"] {
        let resource = Resource {
            account: String::from(account),
            kind: Kind::Github(github::Kind::Organization),
        };
        let client = opened.client(&resource).expect("a client");
        assert!(
            format!("{client:?}").starts_with("github::Client"),
            "{account}"
        );
    }
}

// What a pass lists: a held resource of a kind the provider creates on request is undeclared
// where no declaration names it, and one of a kind that exists with its parent is not planned.
#[test]
fn only_a_kind_created_on_request_is_undeclared() {
    let listed = |kind: Kind| Listed {
        kind,
        id: String::from("1"),
        fields: BTreeMap::new(),
    };
    let accounts = BTreeMap::from([(
        String::from("012-dev"),
        Ok(vec![
            listed(Kind::Github(github::Kind::Organization)),
            listed(Kind::Github(github::Kind::Membership {
                user: "someone".into(),
            })),
        ]
        .into()),
    )]);
    let held = Held::from([(Provider::Github, Ok(accounts))]);
    let plan = Plan::new(
        declaration(&[("github", "012-dev", "", &[])]).resources(),
        &held,
    );
    assert_eq!(
        words(&plan),
        ["github/012-dev/membership/someone undeclared"]
    );
    let questions: Vec<String> = plan
        .questions()
        .map(|question| question.to_string())
        .collect();
    assert_eq!(questions, ["delete github/012-dev/membership/someone"]);
}

/// Bot management as a zone on Cloudflare's per-category AI controls holds it.
fn per_category() -> serde_json::Value {
    json!({
        "enable_js": false, "fight_mode": false, "ai_bots_protection": "disabled",
        "content_bots_protection": "disabled", "crawler_protection": "disabled",
        "ai_training": "disallow", "ai_search": "disabled", "ai_user": "only_on_ad_pages",
        "ai_agents": {
            "anthropic_agent": "disabled", "google_agent": "disabled", "instinct": "disabled",
            "muse": "disabled", "openai_agent": "disabled",
        },
        "is_robots_txt_managed": false, "bot_preference_sync_enabled": false,
        "cf_robots_variant": "policy_only", "ai_bots_migration_opt_out": false,
        "using_latest_model": true,
    })
}

// A change the provider accepts and does not make fails its resource, naming each field sent
// with the value the provider kept, and stops its account; the changes before it stand. Here a
// zone on per-category AI controls accepts `ai_bots_protection` and keeps it disabled.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_the_provider_accepts_and_does_not_make_fails() {
    let declaration = declaration(&[(
        "cloudflare",
        "012.dev",
        r#"
        settings = { ssl = "strict" }
        bot-management = { fight_mode = false, enable_js = false, ai_bots_protection = "block" }
        "#,
        &[],
    )]);
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/cloudflare/zones"))
        .respond_with(answer(json!([{ "id": "zone-1", "name": "012.dev" }])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/cloudflare/zones/zone-1/dns_records"))
        .respond_with(answer(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/cloudflare/zones/zone-1/settings"))
        .respond_with(answer(json!([{ "id": "ssl", "value": "full" }])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/cloudflare/zones/zone-1/bot_management"))
        .respond_with(answer(per_category()))
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/cloudflare/zones/zone-1/settings/ssl"))
        .respond_with(answer(json!({ "id": "ssl", "value": "strict" })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/cloudflare/zones/zone-1/bot_management"))
        .and(body_json(json!({ "ai_bots_protection": "block" })))
        .respond_with(answer(per_category()))
        .expect(1)
        .mount(&server)
        .await;
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    let bot = plan.entries().last().expect("bot management");
    assert_eq!(bot.detail(), "ai_bots_protection: disabled -> block");
    let (passed, lines) = pass(&accounts, &plan, false).await;
    assert_eq!(
        passed.expect_err("stopped").to_string(),
        "stopped: cloudflare/012.dev failed at cloudflare bot_management"
    );
    assert_eq!(
        lines,
        [
            "cloudflare/012.dev/setting/ssl updated value: strict",
            "cloudflare/012.dev/bot_management failed cloudflare accepted the change and kept \
             ai_bots_protection: disabled",
        ]
    );
}

// GitHub accepting an organization's change and keeping its field fails the change likewise.
#[tokio::test(flavor = "multi_thread")]
async fn a_github_change_accepted_and_not_made_fails() {
    let declaration = declaration(&[(
        "github",
        "012-dev",
        "[organization]\nblog = \"012.dev\"",
        &[],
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
        .respond_with(ok(
            json!({ "login": "012-dev", "id": 7, "blog": "old.example" }),
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/github/orgs/012-dev/members"))
        .respond_with(ok(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/github/orgs/012-dev/repos"))
        .respond_with(ok(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/github/orgs/012-dev"))
        .and(body_json(json!({ "blog": "012.dev" })))
        .respond_with(ok(
            json!({ "login": "012-dev", "id": 7, "blog": "old.example" }),
        ))
        .expect(1)
        .mount(&server)
        .await;
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    let (passed, lines) = pass(&accounts, &plan, false).await;
    assert_eq!(
        passed.expect_err("stopped").to_string(),
        "stopped: github/012-dev failed at github organization"
    );
    assert_eq!(
        lines,
        [
            "github/012-dev/organization failed github accepted the change and kept blog: old.example"
        ]
    );
}

/// A Cloudflare refusal of `status`, with the error `code` and `message`.
fn refusal(status: u16, code: u32, message: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({
        "success": false, "errors": [{ "code": code, "message": message }], "messages": [],
        "result": null,
    }))
}

/// Mounts on `server` the zone `012.dev` as `zone-1`, holding `records` and the setting `ssl`
/// as `full`.
async fn zone_holding(server: &MockServer, records: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path("/cloudflare/zones"))
        .respond_with(answer(json!([{ "id": "zone-1", "name": "012.dev" }])))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/cloudflare/zones/zone-1/dns_records"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true, "errors": [], "messages": [], "result": records,
            "result_info": { "page": 1, "total_pages": 1 },
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/cloudflare/zones/zone-1/settings"))
        .respond_with(answer(json!([{ "id": "ssl", "value": "full" }])))
        .mount(server)
        .await;
}

// A resource whose entry changed between the plan and the pass is left alone and named with its
// new entry; the pass reads the account again first, and the verification shown is not asked.
#[tokio::test(flavor = "multi_thread")]
async fn a_resource_changed_since_the_plan_is_left_alone() {
    let declaration = declaration(&[DOMAINS[1]]);
    let server = MockServer::start().await;
    let held = |status: &str| {
        ResponseTemplate::new(200).set_body_json(json!({
            "object": "domain", "id": "d-3", "name": "mail.012.dev", "status": status,
            "region": "us-east-1", "created_at": "2026-01-01T00:00:00.000Z", "records": [],
        }))
    };
    Mock::given(method("GET"))
        .and(path("/resend/domains"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list", "has_more": false,
            "data": [{
                "id": "d-3", "name": "mail.012.dev", "status": "pending", "region": "us-east-1",
                "created_at": "2026-01-01T00:00:00.000Z",
            }],
        })))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/resend/domains/d-3"))
        .respond_with(held("pending"))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/resend/domains/d-3"))
        .respond_with(held("failed"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/resend/domains/d-3/verify"))
        .respond_with(ok(json!({ "object": "domain", "id": "d-3" })))
        .expect(0)
        .mount(&server)
        .await;
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    assert_eq!(words(&plan), ["resend/mail.012.dev/domain changes"]);
    let (passed, lines) = pass(&accounts, &plan, true).await;
    assert_eq!(
        passed.expect_err("left").to_string(),
        "stopped: resend/mail.012.dev/domain changed since the plan"
    );
    assert_eq!(
        lines,
        [
            "resend/mail.012.dev/domain left changed since the plan, now changes status: failed \
          -> verified; asks Resend to verify it"
        ]
    );
}

/// The zone's list of records as Cloudflare answers it: `result` on one page.
fn records(result: serde_json::Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "success": true, "errors": [], "messages": [], "result": result,
        "result_info": { "page": 1, "total_pages": 1 },
    }))
}

// A removal the provider answers absent is confirmed by a read of its account: gone, it is done
// and said to be absent already; still held, the removal fails with the provider's answer, as a
// token without permission is answered not found, and stops its account.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_answered_absent_is_done_only_once_a_read_confirms_it() {
    let declaration = declaration(&[("cloudflare", "012.dev", "", &[])]);
    let stale = json!([{ "id": "old-1", "type": "TXT", "name": "old.012.dev",
                         "content": "\"stale\"", "ttl": 1, "proxied": false }]);
    for gone in [true, false] {
        let server = MockServer::start().await;
        if gone {
            Mock::given(method("GET"))
                .and(path("/cloudflare/zones/zone-1/dns_records"))
                .respond_with(records(stale.clone()))
                .up_to_n_times(2)
                .expect(2)
                .mount(&server)
                .await;
            zone_holding(&server, json!([])).await;
        } else {
            zone_holding(&server, stale.clone()).await;
        }
        Mock::given(method("DELETE"))
            .and(path("/cloudflare/zones/zone-1/dns_records/old-1"))
            .respond_with(refusal(404, 81044, "Record does not exist."))
            .expect(1)
            .mount(&server)
            .await;
        let accounts = accounts(&declaration, &server);
        let plan = accounts.plan().await;
        let (passed, lines) = pass(&accounts, &plan, true).await;
        let record = "cloudflare/012.dev/dns_record/TXT/old.012.dev";
        if gone {
            passed.expect("the pass");
            assert_eq!(
                lines,
                [format!(
                    "{record} absent already; 404: 81044: Record does not exist."
                )]
            );
        } else {
            assert_eq!(
                passed.expect_err("stopped").to_string(),
                "stopped: cloudflare/012.dev failed at cloudflare dns_record deletion"
            );
            assert_eq!(
                lines,
                [format!(
                    "{record} failed refused: still held after a not-found answer: 404: 81044: \
                     Record does not exist."
                )]
            );
        }
    }
}

// An agreed removal whose object is gone when the pass reads the zone again is absent already,
// and nothing is sent.
#[tokio::test(flavor = "multi_thread")]
async fn an_agreed_removal_gone_since_the_plan_is_absent_already() {
    let declaration = declaration(&[("cloudflare", "012.dev", "", &[])]);
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/cloudflare/zones/zone-1/dns_records"))
        .respond_with(records(json!([{
            "id": "old-1", "type": "TXT", "name": "old.012.dev", "content": "\"stale\"",
            "ttl": 1, "proxied": false,
        }])))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    zone_holding(&server, json!([])).await;
    Mock::given(method("DELETE"))
        .respond_with(refusal(404, 81044, "Record does not exist."))
        .expect(0)
        .mount(&server)
        .await;
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    assert_eq!(
        words(&plan),
        ["cloudflare/012.dev/dns_record/TXT/old.012.dev undeclared"]
    );
    let (passed, lines) = pass(&accounts, &plan, true).await;
    passed.expect("the pass");
    assert_eq!(
        lines,
        ["cloudflare/012.dev/dns_record/TXT/old.012.dev absent already"]
    );
}

// Two held records of one type, name and content fail their kind alone: the zone's setting is
// still set.
#[tokio::test(flavor = "multi_thread")]
async fn two_objects_of_one_name_block_their_kind_alone() {
    let declaration = declaration(&[(
        "cloudflare",
        "012.dev",
        "settings = { ssl = \"strict\" }",
        &[("send", SEND)],
    )]);
    let server = MockServer::start().await;
    zone_holding(
        &server,
        json!([
            { "id": "c-1", "type": "CNAME", "name": "send.012.dev", "content": "a.example.net",
              "ttl": 1, "proxied": false },
            { "id": "c-2", "type": "CNAME", "name": "send.012.dev", "content": "a.example.net",
              "ttl": 1, "proxied": false },
        ]),
    )
    .await;
    Mock::given(method("PATCH"))
        .and(path("/cloudflare/zones/zone-1/settings/ssl"))
        .and(body_json(json!({ "value": "strict" })))
        .respond_with(answer(json!({ "id": "ssl", "value": "strict" })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    let (passed, lines) = pass(&accounts, &plan, true).await;
    assert_eq!(
        passed.expect_err("blocked").to_string(),
        "stopped: cloudflare/012.dev at cloudflare dns_record: plan failed"
    );
    assert_eq!(
        lines,
        ["cloudflare/012.dev/setting/ssl updated value: strict"]
    );
}

// An object the provider creates under a name its declaration does not find fails its create,
// as the next plan would create it again.
#[tokio::test(flavor = "multi_thread")]
async fn an_object_created_under_another_name_fails() {
    let declaration = declaration(&[("cloudflare", "012.dev", "", &[("send", SEND)])]);
    let server = MockServer::start().await;
    zone_holding(&server, json!([])).await;
    Mock::given(method("POST"))
        .and(path("/cloudflare/zones/zone-1/dns_records"))
        .respond_with(answer(json!({
            "id": "c-1", "type": "CNAME", "name": "mail.012.dev", "content": "send.example.net",
            "ttl": 1, "proxied": false,
        })))
        .expect(1)
        .mount(&server)
        .await;
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    let (passed, lines) = pass(&accounts, &plan, true).await;
    assert!(passed.is_err());
    assert_eq!(
        lines,
        [
            "cloudflare/012.dev/dns_record/CNAME/send.012.dev failed cloudflare holds it as \
          cloudflare/012.dev/dns_record/CNAME/mail.012.dev send.example.net, not under its \
          declared name"
        ]
    );
}

const DMARC: &str = r#"
[[records]]
type = "TXT"
name = "_dmarc.012.dev"
content = "v=DMARC1; p=quarantine"
"#;

/// Mounts on `server` the zone holding the record `dmarc-1`, `_dmarc.012.dev` with
/// `v=DMARC1; p=none`, which its update answers holding `answered`.
async fn dmarc_held(server: &MockServer, answered: &str) {
    let held = json!({
        "id": "dmarc-1", "type": "TXT", "name": "_dmarc.012.dev", "content": "v=DMARC1; p=none",
        "ttl": 1, "proxied": false,
    });
    zone_holding(server, json!([held])).await;
    Mock::given(method("GET"))
        .and(path("/cloudflare/zones/zone-1/dns_records/dmarc-1"))
        .respond_with(answer(held.clone()))
        .mount(server)
        .await;
    let mut updated = held;
    updated["content"] = json!(answered);
    Mock::given(method("PUT"))
        .and(path("/cloudflare/zones/zone-1/dns_records/dmarc-1"))
        .and(body_partial_json(
            json!({ "content": "v=DMARC1; p=quarantine" }),
        ))
        .respond_with(answer(updated))
        .expect(1)
        .mount(server)
        .await;
    for verb in ["POST", "DELETE"] {
        Mock::given(method(verb))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(server)
            .await;
    }
}

// A record alone at its type and name, declared and held with another content, is changed in
// place: its content is put to the held record's id, nothing is created or deleted, and nothing
// is asked.
#[tokio::test(flavor = "multi_thread")]
async fn a_records_changed_content_is_updated_in_place() {
    let declaration = declaration(&[("cloudflare", "012.dev", "", &[("dmarc", DMARC)])]);
    let server = MockServer::start().await;
    dmarc_held(&server, "v=DMARC1; p=quarantine").await;
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    assert_eq!(
        words(&plan),
        ["cloudflare/012.dev/dns_record/TXT/_dmarc.012.dev changes"]
    );
    assert_eq!(plan.questions().count(), 0);
    let (passed, lines) = pass(&accounts, &plan, false).await;
    passed.expect("the pass");
    assert_eq!(
        lines,
        [
            "cloudflare/012.dev/dns_record/TXT/_dmarc.012.dev updated content: v=DMARC1; \
             p=quarantine"
        ]
    );
}

// A content update the provider accepts and keeps the old content of fails its change.
#[tokio::test(flavor = "multi_thread")]
async fn a_content_update_the_provider_keeps_fails() {
    let declaration = declaration(&[("cloudflare", "012.dev", "", &[("dmarc", DMARC)])]);
    let server = MockServer::start().await;
    dmarc_held(&server, "v=DMARC1; p=none").await;
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    let (passed, lines) = pass(&accounts, &plan, false).await;
    assert!(passed.is_err());
    assert_eq!(
        lines,
        [
            "cloudflare/012.dev/dns_record/TXT/_dmarc.012.dev failed cloudflare accepted the \
             change and kept content: v=DMARC1; p=none"
        ]
    );
}

// A call that outlasts its time limit fails with its outcome unknown.
#[tokio::test(start_paused = true)]
async fn a_call_past_its_time_limit_is_unknown() {
    let outcome: Call<()> = bounded(LIMIT, std::future::pending()).await;
    assert_eq!(
        outcome,
        Err(Failure::Unknown(String::from(
            "timed out after 5m; plan again to read what the provider holds"
        )))
    );
}

/// Mounts on `server` the zone `012.dev` as `zone-1`, holding no record or setting and its bot
/// management as `bot`.
async fn zone_with_bot_management(server: &MockServer, bot: serde_json::Value) {
    zone_holding(server, json!([])).await;
    Mock::given(method("GET"))
        .and(path("/cloudflare/zones/zone-1/bot_management"))
        .respond_with(answer(bot))
        .mount(server)
        .await;
}

// A declared field the provider's answer lacks is noted and never sent; the fields it holds are
// set.
#[tokio::test(flavor = "multi_thread")]
async fn a_declared_field_the_answer_lacks_is_not_sent() {
    let declaration = declaration(&[(
        "cloudflare",
        "012.dev",
        "bot-management = { fight_mode = true, ai_training = \"block\" }",
        &[],
    )]);
    let server = MockServer::start().await;
    zone_with_bot_management(&server, json!({ "fight_mode": false })).await;
    Mock::given(method("PUT"))
        .and(path("/cloudflare/zones/zone-1/bot_management"))
        .and(body_json(json!({ "fight_mode": true })))
        .respond_with(answer(json!({ "fight_mode": true })))
        .expect(1)
        .mount(&server)
        .await;
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    assert_eq!(
        plan.notes(),
        [(
            String::from("cloudflare/012.dev/bot_management"),
            String::from("ai_training is not returned, so it is not compared")
        )]
    );
    let (passed, lines) = pass(&accounts, &plan, false).await;
    passed.expect("the pass");
    assert_eq!(
        lines,
        ["cloudflare/012.dev/bot_management updated fight_mode: true"]
    );
}

// After an update, each field not sent holds the value it held before: one the provider changed
// fails the change, naming the field as held before and after, and stops its account.
#[tokio::test(flavor = "multi_thread")]
async fn a_field_not_sent_that_changes_fails_the_update() {
    let declaration = declaration(&[(
        "cloudflare",
        "012.dev",
        "bot-management = { ai_bots_protection = \"block\" }",
        &[],
    )]);
    let server = MockServer::start().await;
    zone_with_bot_management(&server, per_category()).await;
    let mut reset = per_category();
    reset["ai_bots_protection"] = json!("block");
    reset["ai_search"] = json!("block");
    reset.as_object_mut().expect("an object").remove("ai_user");
    Mock::given(method("PUT"))
        .and(path("/cloudflare/zones/zone-1/bot_management"))
        .and(body_json(json!({ "ai_bots_protection": "block" })))
        .respond_with(answer(reset))
        .expect(1)
        .mount(&server)
        .await;
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    let (passed, lines) = pass(&accounts, &plan, false).await;
    assert_eq!(
        passed.expect_err("stopped").to_string(),
        "stopped: cloudflare/012.dev failed at cloudflare bot_management"
    );
    assert_eq!(
        lines,
        [
            "cloudflare/012.dev/bot_management failed cloudflare changed a field not sent: \
             ai_search: disabled -> block, ai_user: only_on_ad_pages -> none"
        ]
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

// A membership created as `admin` grants ownership of the organization: it is asked, and not
// agreed to, nothing is sent and the pass says it was not created.
#[tokio::test(flavor = "multi_thread")]
async fn a_membership_created_as_admin_is_made_only_when_agreed() {
    let declaration = declaration(&[(
        "github",
        "012-dev",
        "[members.owner]\nrole = \"admin\"",
        &[],
    )]);
    for agree in [false, true] {
        let server = MockServer::start().await;
        empty_organization(&server).await;
        Mock::given(method("PUT"))
            .and(path("/github/orgs/012-dev/memberships/owner"))
            .and(body_json(json!({ "role": "admin" })))
            .respond_with(ok(json!({ "state": "pending", "role": "admin" })))
            .expect(u64::from(agree))
            .mount(&server)
            .await;
        let accounts = accounts(&declaration, &server);
        let plan = accounts.plan().await;
        let questions: Vec<String> = plan
            .questions()
            .map(|question| format!("{question} ({})", question.detail()))
            .collect();
        assert_eq!(
            questions,
            ["create github/012-dev/membership/owner (role: none -> admin)"]
        );
        let (passed, lines) = pass(&accounts, &plan, agree).await;
        passed.expect("the pass");
        let line = if agree {
            "created role: admin"
        } else {
            "left not created: role: none -> admin"
        };
        assert_eq!(lines, [format!("github/012-dev/membership/owner {line}")]);
    }
}

// An agreed removal whose name holds another object when the pass reads the account again is
// left alone and named, and nothing is sent: agreeing named the object the plan showed.
#[tokio::test(flavor = "multi_thread")]
async fn an_agreed_removal_whose_name_holds_another_object_is_left_alone() {
    let declaration = declaration(&[("github", "012-dev", "", &[])]);
    let server = MockServer::start().await;
    let repository = |id: u64| {
        ok(json!([{
            "id": id, "name": "old", "owner": { "login": "012-dev" }, "archived": false,
        }]))
    };
    Mock::given(method("GET"))
        .and(path("/github/orgs/012-dev/repos"))
        .respond_with(repository(23))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/github/orgs/012-dev/repos"))
        .respond_with(repository(24))
        .mount(&server)
        .await;
    undeclared_repository(&server, false, 0).await;
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    assert_eq!(
        plan.questions()
            .map(|question| question.to_string())
            .collect::<Vec<_>>(),
        ["archive github/012-dev/repository/old"]
    );
    let (passed, lines) = pass(&accounts, &plan, true).await;
    assert_eq!(
        passed.expect_err("left").to_string(),
        "stopped: github/012-dev/repository/old changed since the plan"
    );
    assert_eq!(
        lines,
        [
            "github/012-dev/repository/old left changed since the plan, now undeclared archived: \
             false, description:"
        ]
    );
}
