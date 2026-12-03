//! The kinds against GitHub's API served on loopback, and a plan of an account over it.

use expect_test::expect;
use secrecy::SecretString;
use serde::Serialize;
use serde_json::{Value as Json, json};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::deploy_key::Titled;
use super::{DeployKey, Github, Login, Membership, Organization, Repository};
use crate::engine::{
    Accounts, Context, Held, Kind, Listing, Observed, observe, plan, read, render,
};
use crate::fixtures::ok;
use crate::github::{Client, Owner};
use crate::http::{Call, Failure};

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
        let observed = Observed::default();
        let cx = Context {
            account: "012-dev",
            file: &self.owner,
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

    let created = Organization::create(&github, &held.key, &declared).await;
    assert!(matches!(created, Err(Failure::Refused(_))));
    let deleted = Organization::delete(&github, held).await;
    assert!(matches!(deleted, Err(Failure::Refused(_))));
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
    assert!(matches!(deleted, Err(Failure::Refused(_))));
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
    let mut accounts = Accounts::new();
    let client = Client::at("012-dev", SecretString::from(TOKEN), &api(&server));
    let file = read::<Github>("012-dev", ACCOUNT).expect("the file");
    accounts
        .add::<Github>("012-dev", file, Ok(client))
        .expect("the account");
    let plan = plan(&accounts, &observe(&accounts).await);
    expect![[r#"
        github/012-dev/organization/012-dev update blog:  -> 012.dev
        github/012-dev/membership/alice update role: member -> admin
        github/012-dev/membership/bob create
        github/012-dev/repository/website create
        github/012-dev/deploy_key/website/deploy pending github/012-dev/repository/website
        github/012-dev/repository/old retire (read-only once archived)
        github/012-dev/membership/carol delete
    "#]]
    .assert_eq(&render(&plan));
}
