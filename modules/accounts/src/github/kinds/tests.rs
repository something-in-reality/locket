//! The kinds against GitHub's API served on loopback, and a plan of an account over it.

use secrecy::SecretString;
use serde::Serialize;
use serde_json::{Value as Json, json};
use wiremock::matchers::{header, method, path, path_regex, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::deploy_key::Titled;
use super::{DeployKey, Github, Login, Membership, Organization, Repository};
use crate::engine::{
    Accounts, Address, Change, Context, Held, Kind, Known, Listing, Observed, changes, difference,
    entry, observe, plan, read,
};
use crate::github::{Client, Owner};
use crate::http::{Call, Failure, Refusal};
use crate::test_utils::answered;

const TOKEN: &str = "ghp_token_that_names_nobody";

/// The owner `012-dev` with its file, reached through its client.
struct At {
    client: Client,
    owner: Owner,
}

impl std::ops::Deref for At {
    type Target = Client;

    fn deref(&self) -> &Client {
        &self.client
    }
}

impl At {
    /// Lists kind `K` given what the owner's file declares of it.
    async fn list<K: Kind<Provider = Github>>(&self) -> Call<Listing<K>> {
        let accounts = Accounts::new(crate::locket::Locket::empty());
        let observed = Observed::default();
        let cx = Context {
            account: "012-dev",
            file: &self.owner,
            accounts: &accounts,
            observed: &observed,
        };
        K::list(&self.client, &K::desired(&cx).expect("declared")).await
    }
}

/// The owner `012-dev`, whose file is `file`, against `server`.
fn client(file: &str, server: &MockServer) -> At {
    At {
        client: Client::at("012-dev", SecretString::from(TOKEN), &api(server)),
        owner: toml::from_str(file).expect("an owner"),
    }
}

/// The address of GitHub's API as `server` serves it.
fn api(server: &MockServer) -> String {
    format!("{}/github/", server.uri())
}

/// Serves `response` for `verb` at `route` under `/github/`.
async fn serve(server: &MockServer, verb: &str, route: &str, response: ResponseTemplate) {
    Mock::given(method(verb))
        .and(path(format!("/github/{route}")))
        .respond_with(response)
        .mount(server)
        .await;
}

/// Serves the owner `012-dev` as an organization.
async fn organization(server: &MockServer) {
    let owner = json!({ "login": "012-dev", "id": 7, "type": "Organization" });
    serve(server, "GET", "users/012-dev", ok(owner)).await;
}

/// Returns the requests `server` saw, in order: `<METHOD> <route>` and the JSON body, `null`
/// where there is none.
async fn calls(server: &MockServer) -> Vec<(String, Json)> {
    server
        .received_requests()
        .await
        .expect("requests recorded")
        .iter()
        .map(|request| {
            let route = request.url.path().trim_start_matches("/github/");
            let body = serde_json::from_slice(&request.body).unwrap_or(Json::Null);
            (format!("{} {route}", request.method), body)
        })
        .collect()
}

/// Returns `held` as `(key, id, state)`, the state as JSON.
fn shown<K: Kind>(held: &[Held<K>]) -> Vec<(String, String, Json)> {
    held.iter()
        .map(|held| {
            (
                held.key.to_string(),
                held.id.clone(),
                serde_json::to_value(&held.state).expect("a state serializes"),
            )
        })
        .collect()
}

fn json_of(state: &impl Serialize) -> Json {
    serde_json::to_value(state).expect("a state serializes")
}

/// The settings an organization on a free plan holds, with `blog`.
fn settings(blog: &str) -> Json {
    json!({
        "name": "", "billing_email": "", "blog": blog, "description": "",
        "has_organization_projects": false, "has_repository_projects": false,
        "members_can_create_repositories": false,
        "members_can_create_public_repositories": false,
        "members_can_create_private_repositories": false,
    })
}

fn organization_answer(blog: &str) -> Json {
    json!({ "id": 7, "login": "012-dev", "blog": blog, "plan": { "name": "free" } })
}

#[tokio::test(flavor = "multi_thread")]
async fn an_organization_is_listed_where_declared_and_updated_in_its_changed_fields() {
    let server = MockServer::start().await;
    organization(&server).await;
    serve(&server, "GET", "orgs/012-dev", ok(organization_answer(""))).await;
    serve(
        &server,
        "PATCH",
        "orgs/012-dev",
        ok(organization_answer("012.dev")),
    )
    .await;
    let github = client("[organization]\nblog = \"012.dev\"", &server);

    let listing = github.list::<Organization>().await.expect("listed");
    assert_eq!(
        shown(&listing.held),
        [("012-dev".into(), "7".into(), settings(""))]
    );
    let held = &listing.held[0];
    let declared = super::agreeing(
        &serde_json::from_value(json!({ "blog": "012.dev" })).expect("settings"),
        &held.state,
    );
    let updated = Organization::update(&github, held, &declared)
        .await
        .expect("updated");
    assert_eq!(json_of(&updated.state), settings("012.dev"));
    assert_eq!(
        calls(&server).await[2..],
        [(
            "PATCH orgs/012-dev".to_owned(),
            json!({ "blog": "012.dev" })
        )]
    );

    let owned = |call: Call<()>| matches!(call, Err(Failure::Refused(Refusal::Organization { login })) if login == "012-dev");
    let created = Organization::create(&github, &held.key, &declared).await;
    assert!(owned(created.map(drop)));
    assert!(owned(Organization::delete(&github, held).await));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_organization_not_declared_is_not_listed_and_a_user_declaring_one_fails() {
    let server = MockServer::start().await;
    let owner = json!({ "login": "012-dev", "id": 7, "type": "User" });
    serve(&server, "GET", "users/012-dev", ok(owner)).await;
    let undeclared = client("", &server);
    let listing = undeclared.list::<Organization>().await.expect("listed");
    assert!(listing.held.is_empty());
    let declared = client("[organization]\nblog = \"x\"", &server);
    assert!(matches!(
        declared.list::<Organization>().await,
        Err(Failure::Refused(_))
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn memberships_are_listed_by_role_with_invitations_and_set_and_removed() {
    let server = MockServer::start().await;
    organization(&server).await;
    for (role, members) in [
        ("admin", json!([{ "login": "Alice", "id": 1 }])),
        ("member", json!([])),
    ] {
        Mock::given(method("GET"))
            .and(path("/github/orgs/012-dev/members"))
            .and(query_param("role", role))
            .respond_with(ok(members))
            .mount(&server)
            .await;
    }
    serve(
        &server,
        "GET",
        "orgs/012-dev/memberships/carol",
        ok(json!({ "role": "member", "state": "pending" })),
    )
    .await;
    serve(
        &server,
        "PUT",
        "orgs/012-dev/memberships/dave",
        ok(json!({ "role": "admin" })),
    )
    .await;
    serve(
        &server,
        "DELETE",
        "orgs/012-dev/memberships/carol",
        ResponseTemplate::new(204),
    )
    .await;
    let github = client(
        "[members.alice]\nrole = \"admin\"\n[members.carol]\nrole = \"member\"",
        &server,
    );

    let listing = github.list::<Membership>().await.expect("listed");
    assert_eq!(
        shown(&listing.held),
        [
            (
                "alice".into(),
                "012-dev/alice".into(),
                json!({ "role": "admin" })
            ),
            (
                "carol".into(),
                "012-dev/carol".into(),
                json!({ "role": "member" })
            ),
        ]
    );
    let admin = serde_json::from_value(json!({ "role": "admin" })).expect("member");
    let created = Membership::create(&github, &Login::new("dave"), &admin)
        .await
        .expect("created");
    assert_eq!(created.id, "012-dev/dave");
    Membership::delete(&github, &listing.held[1])
        .await
        .expect("deleted");
    let requests = calls(&server).await;
    assert_eq!(
        requests[requests.len() - 2..],
        [
            (
                "PUT orgs/012-dev/memberships/dave".to_owned(),
                json!({ "role": "admin" })
            ),
            (
                "DELETE orgs/012-dev/memberships/carol".to_owned(),
                Json::Null
            ),
        ]
    );
}

fn repository_answer(id: u64, name: &str, description: Json, archived: bool) -> Json {
    json!({
        "id": id, "name": name, "description": description, "private": true,
        "visibility": "private", "has_issues": true, "has_projects": false, "has_wiki": true,
        "archived": archived,
    })
}

fn repository_state(description: &str, archived: bool) -> Json {
    json!({
        "description": description, "visibility": "private", "has_issues": true,
        "has_projects": false, "has_wiki": true, "archived": archived,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repository_is_listed_created_private_then_set_and_updated_in_its_changed_fields() {
    let server = MockServer::start().await;
    organization(&server).await;
    serve(
        &server,
        "GET",
        "orgs/012-dev/repos",
        ok(json!([repository_answer(11, "site", Json::Null, false)])),
    )
    .await;
    serve(
        &server,
        "POST",
        "orgs/012-dev/repos",
        ok(json!({ "id": 12, "name": "new" })),
    )
    .await;
    serve(
        &server,
        "PATCH",
        "repos/012-dev/new",
        ok(json!({ "id": 12, "name": "new" })),
    )
    .await;
    serve(
        &server,
        "GET",
        "repos/012-dev/new",
        ok(repository_answer(12, "new", json!("notes"), false)),
    )
    .await;
    serve(
        &server,
        "GET",
        "repos/012-dev/site",
        ok(repository_answer(11, "site", json!("docs"), false)),
    )
    .await;
    serve(
        &server,
        "PATCH",
        "repos/012-dev/site",
        ok(json!({ "id": 11, "name": "site" })),
    )
    .await;
    let github = client("", &server);

    let listing = github.list::<Repository>().await.expect("listed");
    assert_eq!(
        shown(&listing.held),
        [("site".into(), "11".into(), repository_state("", false))]
    );
    let held = &listing.held[0];

    let desired = super::agreeing(
        &serde_json::from_value(json!({ "description": "docs" })).expect("settings"),
        &held.state,
    );
    let updated = Repository::update(&github, held, &desired)
        .await
        .expect("updated");
    assert_eq!(json_of(&updated.state), repository_state("docs", false));

    let wanted = serde_json::from_value(json!({ "description": "notes", "has_wiki": true }))
        .expect("settings");
    let created = Repository::create(&github, &Login::new("new"), &wanted)
        .await
        .expect("created");
    assert_eq!(
        (created.id.as_str(), json_of(&created.state)),
        ("12", repository_state("notes", false))
    );

    let requests = calls(&server).await;
    assert_eq!(
        requests[2..],
        [
            (
                "PATCH repos/012-dev/site".to_owned(),
                json!({ "description": "docs" })
            ),
            ("GET repos/012-dev/site".to_owned(), Json::Null),
            ("GET users/012-dev".to_owned(), Json::Null),
            (
                "POST orgs/012-dev/repos".to_owned(),
                json!({ "name": "new", "private": true })
            ),
            (
                "PATCH repos/012-dev/new".to_owned(),
                json!({ "description": "notes", "has_wiki": true })
            ),
            ("GET repos/012-dev/new".to_owned(), Json::Null),
        ]
    );
    let deleted = Repository::delete(&github, held).await;
    assert!(
        matches!(deleted, Err(Failure::Refused(Refusal::Archived { .. }))),
        "{deleted:?}"
    );
}

#[test]
fn an_undeclared_repository_retires_to_archived_and_a_held_archived_one_is_left() {
    let crate::engine::Undeclared::Retire(retire) = Repository::UNDECLARED else {
        panic!("a repository is archived")
    };
    let held = serde_json::from_value(repository_state("docs", false)).expect("settings");
    let retired = retire(&held);
    assert_eq!(json_of(&retired), repository_state("docs", true));
    assert_eq!(retire(&retired), retired);
}

/// Returns the repositories the owner's file `file` declares against `observed`.
fn repositories(file: &str, observed: &Observed) -> Vec<(Login, Json)> {
    let owner: Owner = toml::from_str(file).expect("an owner");
    let accounts = Accounts::new(crate::locket::Locket::empty());
    let cx = Context {
        account: "012-dev",
        file: &owner,
        accounts: &accounts,
        observed,
    };
    Repository::desired(&cx)
        .expect("declared")
        .into_iter()
        .map(|(key, known)| match known {
            Known::Now(state) => (key, json_of(&state)),
            Known::After(address) => panic!("{key} waits on {address}"),
        })
        .collect()
}

// The settings every repository shares, `[repository]`, lie under each repository's own, which
// override them.
#[test]
fn shared_repository_settings_lie_under_each_repositorys_own() {
    let file = r#"
        [repository]
        visibility = "private"
        has_wiki = false

        [repositories.website]
        description = "012.dev"
        has_wiki = true

        [repositories.notes]
    "#;
    let declared = repositories(file, &Observed::default());
    assert_eq!(
        declared,
        [
            (
                Login::new("notes"),
                json!({ "visibility": "private", "has_wiki": false })
            ),
            (
                Login::new("website"),
                json!({ "description": "012.dev", "visibility": "private", "has_wiki": true })
            ),
        ]
    );
}

// An archived repository is compared by `archived` alone, so a change to its other fields waits;
// one the file states unarchived is unarchived first and then set as declared, in one update.
#[tokio::test(flavor = "multi_thread")]
async fn an_archived_repository_is_unarchived_then_edited() {
    let archived = Held::<Repository> {
        key: Login::new("site"),
        id: String::from("11"),
        state: serde_json::from_value(repository_state("old", true)).expect("settings"),
    };
    let observed = Observed::default().with("012-dev", vec![archived.clone()]);
    let frozen = repositories("[repositories.site]\ndescription = \"new\"", &observed);
    assert_eq!(
        frozen,
        [(Login::new("site"), repository_state("old", true))]
    );
    let file = "[repositories.site]\ndescription = \"new\"\narchived = false";
    let unarchived = repositories(file, &observed);
    assert_eq!(
        unarchived,
        [(Login::new("site"), repository_state("new", false))]
    );

    let server = MockServer::start().await;
    serve(
        &server,
        "PATCH",
        "repos/012-dev/site",
        ok(json!({ "id": 11, "name": "site" })),
    )
    .await;
    serve(
        &server,
        "GET",
        "repos/012-dev/site",
        ok(repository_answer(11, "site", json!("new"), false)),
    )
    .await;
    let github = client(file, &server);
    let desired = serde_json::from_value(unarchived[0].1.clone()).expect("settings");
    let updated = Repository::update(&github, &archived, &desired)
        .await
        .expect("updated");
    assert_eq!(json_of(&updated.state), repository_state("new", false));
    assert_eq!(
        calls(&server).await,
        [
            (
                "PATCH repos/012-dev/site".to_owned(),
                json!({ "archived": false })
            ),
            (
                "PATCH repos/012-dev/site".to_owned(),
                json!({ "description": "new" })
            ),
            ("GET repos/012-dev/site".to_owned(), Json::Null),
        ]
    );
}

const KEY: &str = "ssh-ed25519 AAAAC3Nza";

fn key_answer(id: u64, title: &str, key: &str) -> Json {
    json!({ "id": id, "title": title, "key": key, "read_only": true })
}

#[tokio::test(flavor = "multi_thread")]
async fn deploy_keys_are_listed_by_repository_normalised_created_and_deleted() {
    let server = MockServer::start().await;
    serve(
        &server,
        "GET",
        "repos/012-dev/site/keys",
        ok(json!([key_answer(9, "deploy", &format!("{KEY} comment"))])),
    )
    .await;
    serve(
        &server,
        "GET",
        "repos/012-dev/gone/keys",
        ResponseTemplate::new(404).set_body_json(json!({ "message": "Not Found" })),
    )
    .await;
    serve(
        &server,
        "POST",
        "repos/012-dev/site/keys",
        ok(key_answer(10, "ci", KEY)),
    )
    .await;
    serve(
        &server,
        "DELETE",
        "repos/012-dev/site/keys/9",
        ResponseTemplate::new(204),
    )
    .await;
    let file = "[repositories.site.deploy-keys.deploy]\nkey = \"ssh-ed25519 AAAAC3Nza comment\"\n\
                [repositories.gone.deploy-keys.deploy]\nkey = \"ssh-ed25519 AAAAC3Nza\"";
    let github = client(file, &server);

    let listing = github.list::<DeployKey>().await.expect("listed");
    assert_eq!(
        shown(&listing.held),
        [(
            "site/deploy".into(),
            "9".into(),
            json!({ "key": KEY, "read_only": true })
        )]
    );
    let held = &listing.held[0];
    let key = Titled {
        repository: Login::new("site"),
        title: "ci".into(),
    };
    let state = held.state.clone();
    assert!(DeployKey::replaces(
        &state,
        &serde_json::from_value(json!({ "key": KEY, "read_only": false })).expect("key")
    ));
    let created = DeployKey::create(&github, &key, &state)
        .await
        .expect("created");
    assert_eq!(created.id, "10");
    DeployKey::delete(&github, held).await.expect("deleted");
    let requests = calls(&server).await;
    assert_eq!(
        requests[2..],
        [
            (
                "POST repos/012-dev/site/keys".to_owned(),
                json!({ "title": "ci", "key": KEY, "read_only": true })
            ),
            ("DELETE repos/012-dev/site/keys/9".to_owned(), Json::Null),
        ]
    );
}

const ACCOUNT: &str = r#"
[organization]
blog = "012.dev"

[members.alice]
role = "admin"

[members.bob]
role = "member"

[repository]
visibility = "private"

[repositories.website]
description = "012.dev"

[repositories.website.deploy-keys.deploy]
key = "ssh-ed25519 AAAAC3Nza"
read_only = true
"#;

#[tokio::test]
async fn a_plan_of_an_account_states_each_kind_in_its_order() {
    let server = MockServer::start().await;
    organization(&server).await;
    serve(&server, "GET", "orgs/012-dev", ok(organization_answer(""))).await;
    for (role, members) in [
        ("admin", json!([])),
        (
            "member",
            json!([{ "login": "alice", "id": 1 }, { "login": "carol", "id": 3 }]),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path("/github/orgs/012-dev/members"))
            .and(query_param("role", role))
            .respond_with(ok(members))
            .mount(&server)
            .await;
    }
    serve(
        &server,
        "GET",
        "orgs/012-dev/memberships/bob",
        ResponseTemplate::new(404).set_body_json(json!({ "message": "Not Found" })),
    )
    .await;
    serve(
        &server,
        "GET",
        "orgs/012-dev/repos",
        ok(json!([repository_answer(13, "old", Json::Null, false)])),
    )
    .await;
    serve(
        &server,
        "GET",
        "repos/012-dev/website/keys",
        ResponseTemplate::new(404).set_body_json(json!({ "message": "Not Found" })),
    )
    .await;
    let mut accounts = Accounts::new(crate::locket::Locket::empty());
    let client = Client::at("012-dev", SecretString::from(TOKEN), &api(&server));
    let file = read::<Github>("012-dev", &ACCOUNT.parse().expect("TOML")).expect("the file");
    accounts.add::<Github>("012-dev", file, Ok(client));
    let plan = plan(&accounts, &observe(&accounts).await);
    let update = |field, held, declared| Change::Update(vec![difference(field, held, declared)]);
    let website = Address::of::<Repository>("012-dev", &Login::new("website"));
    assert_eq!(
        changes(&plan),
        [
            entry(
                "github/012-dev/organization/012-dev",
                update("blog", json!(""), json!("012.dev"))
            ),
            entry(
                "github/012-dev/membership/alice",
                update("role", json!("member"), json!("admin"))
            ),
            entry("github/012-dev/membership/bob", Change::Create),
            entry("github/012-dev/repository/website", Change::Create),
            entry(
                "github/012-dev/deploy_key/website/deploy",
                Change::Pending(website)
            ),
            entry("github/012-dev/repository/old", Change::Retire),
            entry("github/012-dev/membership/carol", Change::Delete),
        ]
    );
    let effects: Vec<_> = plan.entries.iter().map(|entry| entry.effect).collect();
    assert_eq!(
        effects,
        [
            None,
            None,
            None,
            None,
            None,
            Some("read-only once archived"),
            None
        ]
    );
}

/// Returns GitHub's refusal of `status` with `message`.
fn refused(status: u16, message: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({ "message": message }))
}

/// Serves `response` for every request under `/github/`.
async fn serve_rest(server: &MockServer, response: ResponseTemplate) {
    Mock::given(path_regex("^/github/"))
        .respond_with(response)
        .mount(server)
        .await;
}

/// The repository `name`, `1`, held with `state`.
fn held_repository(name: &str, state: Json) -> Held<Repository> {
    Held {
        key: Login::new(name),
        id: String::from("1"),
        state: serde_json::from_value(state).expect("settings"),
    }
}

/// Sets `has_wiki` of the repository `name` of `github`, held without it.
async fn wiki(github: &Client, name: &str) -> Call<Held<Repository>> {
    let held = held_repository(name, json!({ "has_wiki": false }));
    let desired = serde_json::from_value(json!({ "has_wiki": true })).expect("settings");
    Repository::update(github, &held, &desired).await
}

// Every request names locket among its agents (octocrab names itself too), the token and the
// API version.
#[tokio::test(flavor = "multi_thread")]
async fn requests_carry_the_token_the_agent_and_the_api_version() {
    let server = MockServer::start().await;
    Mock::given(method("PATCH"))
        .and(path("/github/repos/012-dev/notes"))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .and(|request: &wiremock::Request| {
            (request.headers.get_all("user-agent").iter())
                .any(|value| value == crate::http::agent().as_str())
        })
        .and(header("accept", "application/vnd.github+json"))
        .and(header("x-github-api-version", "2022-11-28"))
        .respond_with(ok(json!({ "id": 5, "name": "notes", "has_wiki": true })))
        .expect(1)
        .mount(&server)
        .await;
    serve(
        &server,
        "GET",
        "repos/012-dev/notes",
        ok(json!({ "id": 5, "name": "notes", "has_wiki": true })),
    )
    .await;
    let updated = wiki(&client("", &server), "notes").await.expect("updated");
    assert_eq!(updated.state.has_wiki, Some(true));
}

// A 404 is absent, a 403 a refusal, and a server error unknown.
#[tokio::test(flavor = "multi_thread")]
async fn a_missing_object_is_absent_a_forbidden_change_refused_and_a_server_error_unknown() {
    let server = MockServer::start().await;
    serve(
        &server,
        "PATCH",
        "repos/012-dev/a",
        refused(404, "Not Found"),
    )
    .await;
    serve(
        &server,
        "PATCH",
        "repos/012-dev/b",
        refused(502, "Bad Gateway"),
    )
    .await;
    let admin = refused(403, "Must have admin rights");
    serve(&server, "PATCH", "repos/012-dev/c", admin).await;
    let github = client("", &server);
    let failure = async |name| wiki(&github, name).await.map(|held| held.id);
    assert_eq!(
        failure("a").await,
        Err(Failure::Absent(String::from("404: Not Found")))
    );
    assert_eq!(
        failure("b").await,
        Err(Failure::Unknown(String::from("502: Bad Gateway")))
    );
    assert_eq!(
        failure("c").await,
        Err(answered("403: Must have admin rights"))
    );
}

// A 403 or 429 is a rate limit when it states a wait in `Retry-After`, or in
// `X-RateLimit-Reset` with none remaining, or says so in its message; one that states no wait
// is a minute, and a stated wait lies between a second and an hour. Any other answer is none.
#[test]
fn a_rate_limit_is_read_from_its_status_headers_and_message() {
    use ::http::{HeaderMap, HeaderValue};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use crate::github::limit;

    let headers = |pairs: &[(&'static str, String)]| {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            let value = HeaderValue::from_str(value).expect("a header value");
            headers.insert(*name, value);
        }
        headers
    };
    let seconds = Duration::from_secs;
    let retry = |value: &str| headers(&[("retry-after", value.to_owned())]);
    assert_eq!(limit(403, Some(&retry("7")), "forbidden"), Some(seconds(7)));
    assert_eq!(limit(429, Some(&retry("7")), ""), Some(seconds(7)));
    assert_eq!(limit(403, Some(&retry("0")), ""), Some(seconds(1)));
    assert_eq!(limit(403, Some(&retry("999999")), ""), Some(seconds(3600)));
    assert_eq!(limit(404, Some(&retry("7")), "rate limit"), None);

    let reset = |remaining: &str, at: u64| {
        headers(&[
            ("x-ratelimit-remaining", remaining.to_owned()),
            ("x-ratelimit-reset", at.to_string()),
        ])
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("after the epoch")
        .as_secs();
    let wait = limit(403, Some(&reset("0", now + 90)), "forbidden").expect("a rate limit");
    assert!(wait > seconds(85) && wait <= seconds(90), "{wait:?}");
    assert_eq!(
        limit(403, Some(&reset("0", now - 90)), "forbidden"),
        Some(seconds(1))
    );
    assert_eq!(limit(403, Some(&reset("5", now + 90)), "forbidden"), None);
    assert_eq!(
        limit(403, Some(&reset("5", now + 90)), "api rate limit exceeded"),
        Some(seconds(60))
    );
    assert_eq!(
        limit(403, None, "you have exceeded a secondary rate limit"),
        Some(seconds(60))
    );
    assert_eq!(limit(429, None, ""), Some(seconds(60)));
    assert_eq!(limit(403, None, "must have admin rights"), None);
    assert_eq!(limit(422, None, "rate limit"), None);
}

// A rate limit that outlasts the budget fails the change as rate limited, with the wait
// GitHub stated; one within it is waited out, and the request is sent again.
#[tokio::test(flavor = "multi_thread")]
async fn a_rate_limit_is_waited_out_within_the_budget_and_limited_past_it() {
    use std::time::{Duration, Instant};

    let server = MockServer::start().await;
    let secondary = refused(403, "You have exceeded a secondary rate limit.")
        .insert_header("retry-after", "600");
    serve(&server, "PATCH", "repos/012-dev/long", secondary).await;
    let outcome = wiki(&client("", &server), "long").await.map(|held| held.id);
    assert_eq!(
        outcome,
        Err(Failure::Limited {
            after: Some(Duration::from_secs(600)),
            message: String::from("403: You have exceeded a secondary rate limit."),
        })
    );
    assert_eq!(calls(&server).await.len(), 1);

    let waiting = MockServer::start().await;
    Mock::given(method("PATCH"))
        .and(path("/github/repos/012-dev/short"))
        .respond_with(refused(429, "Slow down").insert_header("retry-after", "1"))
        .up_to_n_times(1)
        .mount(&waiting)
        .await;
    serve_rest(&waiting, ok(json!({ "id": 1, "name": "short" }))).await;
    let started = Instant::now();
    let updated = wiki(&client("", &waiting), "short").await;
    assert!(updated.is_ok(), "{updated:?}");
    assert!(started.elapsed() >= Duration::from_secs(1));
    let patches = (calls(&waiting).await.into_iter())
        .filter(|(call, _)| call == "PATCH repos/012-dev/short")
        .count();
    assert_eq!(patches, 2);
}

// GitHub asks one second between writes of a token; the client's pace keeps the gap between
// two writes and holds no read.
#[tokio::test(flavor = "multi_thread")]
async fn writes_keep_the_gap_and_reads_do_not() {
    use std::time::{Duration, Instant};

    use crate::github::WRITE_GAP;
    use crate::github::repository::RepositoryAnswer;
    use crate::http::Pace;

    assert_eq!(WRITE_GAP, Duration::from_secs(1));
    let server = MockServer::start().await;
    serve_rest(&server, ok(json!({ "id": 1, "name": "r" }))).await;
    let gap = Duration::from_millis(400);
    let github = Client {
        pace: Pace::new(gap),
        ..Client::at("012-dev", SecretString::from(TOKEN), &api(&server))
    };
    let started = Instant::now();
    for _ in 0..2 {
        let updated = wiki(&github, "r").await;
        assert!(updated.is_ok(), "{updated:?}");
    }
    assert!(started.elapsed() >= gap, "{:?}", started.elapsed());

    let started = Instant::now();
    for _ in 0..3 {
        let read = github.fetch::<RepositoryAnswer>("repos/012-dev/r").await;
        assert!(read.is_ok(), "{:?}", read.err());
    }
    assert!(started.elapsed() < gap, "{:?}", started.elapsed());
}

// A 422 states what it found wanting in its errors: a visibility already held is success
// whichever member says so, and any other is a refusal with every detail.
#[tokio::test(flavor = "multi_thread")]
async fn a_validation_answer_is_read_with_its_errors() {
    let held = MockServer::start().await;
    let already = ResponseTemplate::new(422).set_body_json(json!({
        "message": "Validation Failed",
        "errors": [{
            "resource": "Repository", "code": "custom", "field": "visibility",
            "message": "Visibility is already private",
        }],
    }));
    serve(&held, "PATCH", "repos/012-dev/r", already).await;
    let answer = json!({ "id": 1, "name": "r", "visibility": "private" });
    serve(&held, "GET", "repos/012-dev/r", ok(answer)).await;
    let public = held_repository("r", json!({ "visibility": "public" }));
    let private = serde_json::from_value(json!({ "visibility": "private" })).expect("settings");
    let updated = Repository::update(&client("", &held), &public, &private).await;
    assert!(updated.is_ok(), "{updated:?}");

    let invalid = MockServer::start().await;
    let wanting = ResponseTemplate::new(422).set_body_json(json!({
        "message": "Validation Failed",
        "errors": [
            { "resource": "Repository", "code": "custom", "field": "name",
              "message": "name already exists on this account" },
            "plain",
            { "resource": "Repository", "code": "invalid", "field": "homepage" },
        ],
    }));
    serve(&invalid, "PATCH", "repos/012-dev/r", wanting).await;
    assert_eq!(
        wiki(&client("", &invalid), "r").await.map(|held| held.id),
        Err(answered(
            "422: Validation Failed: name already exists on this account; plain; \
             homepage invalid"
        ))
    );
}

// A list follows the `Link` header to its next page.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_follows_its_next_page() {
    use crate::github::UserAnswer;

    let server = MockServer::start().await;
    let next = format!("{}/github/orgs/o/members?per_page=100&page=2", server.uri());
    Mock::given(method("GET"))
        .and(path("/github/orgs/o/members"))
        .and(query_param("page", "2"))
        .respond_with(ok(json!([{ "login": "second" }])))
        .mount(&server)
        .await;
    let first = ok(json!([{ "login": "first" }]))
        .insert_header("link", format!("<{next}>; rel=\"next\"").as_str());
    serve(&server, "GET", "orgs/o/members", first).await;
    let github = client("", &server);
    let users: Vec<UserAnswer> = (github.client.list("orgs/o/members").await).expect("listed");
    let logins: Vec<&str> = users.iter().map(|user| user.login.as_str()).collect();
    assert_eq!(logins, ["first", "second"]);
}

// The repositories of an owner GitHub holds as a user, spelled with capitals, are listed as the
// token's own, and a description GitHub holds as `null` is held as `""`.
#[tokio::test(flavor = "multi_thread")]
async fn a_users_repositories_are_the_tokens_own() {
    let server = MockServer::start().await;
    let user = json!({ "login": "012-Dev", "id": 5, "type": "User" });
    serve(&server, "GET", "users/012-dev", ok(user)).await;
    serve(&server, "GET", "user", ok(json!({ "login": "012-Dev" }))).await;
    let repositories = json!([{
        "id": 31, "name": "notes", "owner": { "login": "012-Dev" },
        "description": null, "private": true, "has_issues": true,
    }]);
    serve(&server, "GET", "user/repos", ok(repositories)).await;
    let github = client("[repositories.notes]", &server);
    let listing = github.list::<Repository>().await.expect("listed");
    assert_eq!(
        shown(&listing.held),
        [(
            String::from("notes"),
            String::from("31"),
            json!({ "description": "", "visibility": "private", "has_issues": true })
        )]
    );
}

/// Returns an answer of 200 with `body`, as GitHub answers.
fn ok(body: Json) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}
