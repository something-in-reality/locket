use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::kind::Kind as _;
use ::http::{HeaderMap, HeaderValue};
use secrecy::SecretString;
use serde_json::{Value as Json, json};
use wiremock::matchers::{any, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{
    Client, Kind, Owner, RepositoryAnswer, RepositoryTable, UserAnswer, WRITE_GAP, key_tokens,
    limit,
};
use crate::fixtures::{given, ok};
use crate::http::{Call, Failure, Pace};
use crate::plan::{Fields, Listed};
use crate::provider::Provider as _;
use crate::resource::Kind as ResourceKind;

/// An owner's login and its declaration.
type Account = (String, Owner);

const TOKEN: &str = "ghp_token_that_names_nobody";

/// The owner `login` declared by `default`, its file without repositories, and its
/// repositories' tables, each by name.
fn account(login: &str, default: &str, repositories: &[(&str, &str)]) -> Account {
    let repositories = repositories.iter().map(|(name, text)| {
        let repository = toml::from_str(text).expect("a repository");
        ((*name).to_owned(), repository)
    });
    let mut owner: Owner = toml::from_str(default).expect("an owner");
    owner.repositories.extend(repositories);
    (login.to_owned(), owner)
}

/// The client of `account` against `server`.
fn client(account: &Account, server: &MockServer) -> Client {
    let api = format!("{}/github/", server.uri());
    Client::at(&account.0, SecretString::from(TOKEN), &api)
}

/// Reads `account` by `github`, with the kinds it declares.
async fn read(github: &Client, account: &Account) -> Call<Vec<Listed>> {
    let kinds: Vec<Kind> = account
        .1
        .resources()
        .into_iter()
        .map(|(kind, _)| kind)
        .collect();
    github
        .read(&kinds.iter().collect::<Vec<_>>())
        .await
        .map(|listing| listing.listed)
}

/// An answer of `status` with GitHub's `message`.
fn refused(status: u16, message: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({ "message": message }))
}

/// Serves `response` for `verb` at `route` under `/github/`.
async fn serve(server: &MockServer, verb: &str, route: &str, response: ResponseTemplate) {
    Mock::given(method(verb))
        .and(path(format!("/github/{route}")))
        .respond_with(response)
        .mount(server)
        .await;
}

/// Serves every other request with `response`.
async fn serve_rest(server: &MockServer, response: ResponseTemplate) {
    Mock::given(any())
        .respond_with(response)
        .mount(server)
        .await;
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

/// The kind of `listed`, as the record names it, with its fields.
fn held(listed: &[Listed]) -> Vec<(String, Json)> {
    listed
        .iter()
        .map(|listed| {
            let ResourceKind::Forge(kind) = &listed.kind else {
                panic!("a GitHub resource");
            };
            (
                format!("{kind} {}", listed.id),
                serde_json::to_value(&listed.fields).expect("fields"),
            )
        })
        .collect()
}

/// Serves an organization `012-dev` that holds no repository, with `organization` as its
/// answer, and the members `admin` and `member` list.
async fn organization(server: &MockServer, organization: Json, admin: Json, member: Json) {
    serve(
        server,
        "GET",
        "users/012-dev",
        ok(json!({ "login": "012-dev", "id": 7, "type": "Organization" })),
    )
    .await;
    serve(server, "GET", "orgs/012-dev", ok(organization)).await;
    for (role, members) in [("admin", admin), ("member", member)] {
        Mock::given(method("GET"))
            .and(path("/github/orgs/012-dev/members"))
            .and(query_param("role", role))
            .respond_with(ok(members))
            .mount(server)
            .await;
    }
    serve(server, "GET", "orgs/012-dev/repos", ok(json!([]))).await;
}

/// Returns an object GitHub holds as `id`, as an update takes it.
fn at(id: &str) -> Listed {
    Listed {
        kind: ResourceKind::Forge(Kind::Organization),
        id: id.into(),
        fields: Fields::new(),
    }
}

fn repository(name: &str) -> Kind {
    Kind::Repository { name: name.into() }
}

/// A deploy key as GitHub answers it: every field octocrab's `DeployKey` requires.
fn deploy_key(id: u64, title: &str, key: &str, read_only: bool) -> Json {
    json!({
        "id": id, "title": title, "key": key, "read_only": read_only, "verified": true,
        "url": format!("https://api.github.com/repos/o/r/keys/{id}"),
        "created_at": "2026-01-01T00:00:00Z",
    })
}

/// A created repository as GitHub answers it: every field octocrab's `Repository` requires.
fn created(id: u64, name: &str) -> Json {
    json!({ "id": id, "name": name, "url": format!("https://api.github.com/repos/o/{name}") })
}

fn membership(user: &str) -> Kind {
    Kind::Membership { user: user.into() }
}

// Every request names locket among its agents (octocrab names itself too), the token and the
// API version; no answer names the token.
#[tokio::test(flavor = "multi_thread")]
async fn requests_carry_the_token_the_agent_and_the_api_version() {
    let server = MockServer::start().await;
    Mock::given(method("PATCH"))
        .and(path("/github/repos/someone/notes"))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .and(|request: &wiremock::Request| {
            request
                .headers
                .get_all("user-agent")
                .iter()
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
        "repos/someone/notes",
        ok(json!({ "id": 5, "name": "notes", "has_wiki": true })),
    )
    .await;
    let github = client(&account("someone", "", &[]), &server);
    let updated = github
        .update(
            &repository("notes"),
            &at("5"),
            &given(json!({ "has_wiki": true })),
        )
        .await
        .expect("updated");
    assert_eq!(updated.fields["has_wiki"], json!(true));
}

// A 404 is absent, a 403 a refusal, and a server error no answer; a rate limit is waited
// out ([`crate::http`]'s tests).
#[tokio::test(flavor = "multi_thread")]
async fn a_missing_object_is_absent_a_forbidden_change_refused_and_a_server_error_unknown() {
    let server = MockServer::start().await;
    serve(&server, "PATCH", "repos/o/a", refused(404, "Not Found")).await;
    serve(&server, "PATCH", "repos/o/b", refused(502, "Bad Gateway")).await;
    serve(
        &server,
        "PATCH",
        "repos/o/c",
        refused(403, "Must have admin rights"),
    )
    .await;
    let github = client(&account("o", "", &[]), &server);
    let fields = given(json!({ "has_wiki": true }));
    let outcome = |name: &'static str| {
        let github = github.clone();
        let fields = fields.clone();
        async move { github.update(&repository(name), &at("1"), &fields).await }
    };
    assert_eq!(
        outcome("a").await,
        Err(Failure::Absent(String::from("404: Not Found")))
    );
    assert_eq!(
        outcome("b").await,
        Err(Failure::Unknown(String::from("502: Bad Gateway")))
    );
    assert_eq!(
        outcome("c").await,
        Err(Failure::Refused(String::from(
            "403: Must have admin rights"
        )))
    );
}

// A repository is created private in an organization, then given its own fields and, last,
// its visibility.
#[tokio::test(flavor = "multi_thread")]
async fn an_organization_repository_is_created_private_then_set_in_order() {
    let server = MockServer::start().await;
    serve(
        &server,
        "GET",
        "users/012-dev",
        ok(json!({ "login": "012-dev", "id": 7, "type": "Organization" })),
    )
    .await;
    serve_rest(&server, ok(created(22, "x"))).await;
    let github = client(&account("012-dev", "", &[]), &server);
    let fields = given(json!({
        "description": "d",
        "has_wiki": false,
        "visibility": "internal",
    }));
    let created = github.create(&repository("x"), &fields).await;
    assert!(created.is_ok(), "{created:?}");
    assert_eq!(
        calls(&server).await,
        [
            (String::from("GET users/012-dev"), Json::Null),
            (
                String::from("POST orgs/012-dev/repos"),
                json!({ "name": "x", "private": true })
            ),
            (
                String::from("PATCH repos/012-dev/x"),
                json!({ "description": "d", "has_wiki": false })
            ),
            (
                String::from("PATCH repos/012-dev/x"),
                json!({ "visibility": "internal" })
            ),
            (String::from("GET repos/012-dev/x"), Json::Null),
        ]
    );
}

// A user owner's repository is created as the token's user.
#[tokio::test(flavor = "multi_thread")]
async fn a_user_repository_is_created_under_the_tokens_user() {
    let server = MockServer::start().await;
    serve(
        &server,
        "GET",
        "users/someone",
        ok(json!({ "login": "someone", "id": 5, "type": "User" })),
    )
    .await;
    serve_rest(&server, ok(created(31, "notes"))).await;
    let github = client(&account("someone", "", &[]), &server);
    let created = github.create(&repository("notes"), &Fields::new()).await;
    assert!(created.is_ok(), "{created:?}");
    assert_eq!(
        calls(&server).await,
        [
            (String::from("GET users/someone"), Json::Null),
            (
                String::from("POST user/repos"),
                json!({ "name": "notes", "private": true })
            ),
            (String::from("GET repos/someone/notes"), Json::Null),
        ]
    );
}

// GitHub answering that the visibility is already the one asked is success.
#[tokio::test(flavor = "multi_thread")]
async fn a_visibility_already_held_is_success() {
    let server = MockServer::start().await;
    serve(
        &server,
        "PATCH",
        "repos/o/r",
        refused(422, "Validation Failed: Visibility is already private"),
    )
    .await;
    serve(
        &server,
        "GET",
        "repos/o/r",
        ok(json!({ "id": 1, "name": "r", "visibility": "private" })),
    )
    .await;
    let github = client(&account("o", "", &[]), &server);
    let fields = given(json!({ "visibility": "private" }));
    let updated = github.update(&repository("r"), &at("1"), &fields).await;
    assert!(updated.is_ok(), "{updated:?}");
    assert_eq!(
        calls(&server).await,
        [
            (
                String::from("PATCH repos/o/r"),
                json!({ "visibility": "private" })
            ),
            (String::from("GET repos/o/r"), Json::Null),
        ]
    );
}

// A visibility change that meets another operation still running is asked again.
#[tokio::test(flavor = "multi_thread")]
async fn a_visibility_change_waits_for_a_running_operation() {
    let server = MockServer::start().await;
    Mock::given(method("PATCH"))
        .and(path("/github/repos/o/r"))
        .respond_with(refused(
            422,
            "A previous repository operation is still in progress",
        ))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    serve_rest(
        &server,
        ok(json!({ "id": 1, "name": "r", "archived": false })),
    )
    .await;
    let github = client(&account("o", "", &[]), &server);
    let fields = given(json!({ "visibility": "public" }));
    let updated = github.update(&repository("r"), &at("1"), &fields).await;
    assert!(updated.is_ok(), "{updated:?}");
    let patches = calls(&server)
        .await
        .into_iter()
        .filter(|(call, _)| call == "PATCH repos/o/r")
        .count();
    assert_eq!(patches, 2);
}

// Any other refusal of a visibility change fails the update.
#[tokio::test(flavor = "multi_thread")]
async fn another_refusal_of_a_visibility_change_fails() {
    let server = MockServer::start().await;
    serve(
        &server,
        "PATCH",
        "repos/o/r",
        refused(422, "Validation Failed"),
    )
    .await;
    serve_rest(&server, ok(json!({ "archived": false }))).await;
    let github = client(&account("o", "", &[]), &server);
    let fields = given(json!({ "visibility": "public" }));
    let outcome = github.update(&repository("r"), &at("1"), &fields).await;
    assert_eq!(
        outcome,
        Err(Failure::Refused(String::from("422: Validation Failed")))
    );
}

// A repository's fields are edited in the order GitHub takes them: an unarchive first, an
// archive last. A change GitHub refuses because the repository is archived fails.
#[tokio::test(flavor = "multi_thread")]
async fn a_repository_is_unarchived_first_and_archived_last() {
    let archived = MockServer::start().await;
    Mock::given(method("PATCH"))
        .and(path("/github/repos/o/r"))
        .respond_with(refused(403, "Repository was archived so is read-only."))
        .mount(&archived)
        .await;
    let github = client(&account("o", "", &[]), &archived);
    let fields = given(json!({ "description": "d" }));
    assert_eq!(
        github.update(&repository("r"), &at("1"), &fields).await,
        Err(Failure::Refused(String::from(
            "403: Repository was archived so is read-only."
        )))
    );
    assert_eq!(calls(&archived).await.len(), 1);

    let archiving = MockServer::start().await;
    serve_rest(&archiving, ok(json!({ "id": 1, "name": "r" }))).await;
    let github = client(&account("o", "", &[]), &archiving);
    let fields = given(json!({ "archived": true, "description": "d" }));
    github
        .update(&repository("r"), &at("1"), &fields)
        .await
        .expect("updated");
    assert_eq!(
        calls(&archiving).await,
        [
            (
                String::from("PATCH repos/o/r"),
                json!({ "description": "d" })
            ),
            (String::from("PATCH repos/o/r"), json!({ "archived": true })),
            (String::from("GET repos/o/r"), Json::Null),
        ]
    );

    let unarchiving = MockServer::start().await;
    serve_rest(&unarchiving, ok(json!({ "id": 1, "name": "r" }))).await;
    let github = client(&account("o", "", &[]), &unarchiving);
    let fields = given(json!({ "archived": false, "description": "d" }));
    github
        .update(&repository("r"), &at("1"), &fields)
        .await
        .expect("updated");
    assert_eq!(
        calls(&unarchiving).await,
        [
            (
                String::from("PATCH repos/o/r"),
                json!({ "archived": false })
            ),
            (
                String::from("PATCH repos/o/r"),
                json!({ "description": "d" })
            ),
            (String::from("GET repos/o/r"), Json::Null),
        ]
    );
}

// A deploy key is created with its title and deleted by its id; a delete GitHub refuses, as
// of an archived repository, fails.
#[tokio::test(flavor = "multi_thread")]
async fn a_deploy_key_is_created_and_deleted() {
    let server = MockServer::start().await;
    serve(
        &server,
        "DELETE",
        "repos/o/archived/keys/41",
        refused(403, "Repository was archived so is read-only."),
    )
    .await;
    serve(
        &server,
        "DELETE",
        "repos/o/r/keys/41",
        ResponseTemplate::new(204),
    )
    .await;
    serve(
        &server,
        "DELETE",
        "repos/o/open/keys/41",
        refused(403, "Resource not accessible by personal access token"),
    )
    .await;
    serve(
        &server,
        "POST",
        "repos/o/open/keys",
        ResponseTemplate::new(201).set_body_json(deploy_key(
            42,
            "deploy",
            "ssh-ed25519 AAAA",
            true,
        )),
    )
    .await;
    let github = client(&account("o", "", &[]), &server);
    let key = |repository: &str| Kind::DeployKey {
        repository: repository.into(),
        title: "deploy".into(),
    };
    let fields = given(json!({ "key": "ssh-ed25519 AAAA me@host", "read_only": true }));
    let created = github.create(&key("open"), &fields).await.expect("created");
    assert_eq!(created.id, "42");
    assert_eq!(
        serde_json::to_value(&created.fields).expect("json"),
        json!({ "key": "ssh-ed25519 AAAA", "read_only": true })
    );
    assert_eq!(
        calls(&server).await,
        [(
            String::from("POST repos/o/open/keys"),
            json!({ "title": "deploy", "key": "ssh-ed25519 AAAA me@host", "read_only": true })
        )]
    );
    assert_eq!(github.delete(&key("r"), "41").await, Ok(()));
    assert!(matches!(
        github.delete(&key("archived"), "41").await,
        Err(Failure::Refused(message)) if message.starts_with("403")
    ));
    assert_eq!(
        calls(&server).await[1..],
        [
            (String::from("DELETE repos/o/r/keys/41"), Json::Null),
            (String::from("DELETE repos/o/archived/keys/41"), Json::Null),
        ]
    );
    assert!(matches!(
        github.delete(&key("open"), "41").await,
        Err(Failure::Refused(message)) if message.starts_with("403")
    ));
}

// A key is held as its declaration states it when its type and base64 are the same, and
// otherwise as its type and base64.
#[tokio::test(flavor = "multi_thread")]
async fn a_deploy_keys_text_is_compared_by_its_type_and_base64() {
    assert_eq!(
        key_tokens(
            "  ssh-ed25519   AAAA	me@host with words
"
        ),
        Some(("ssh-ed25519", "AAAA"))
    );
    assert_eq!(key_tokens("ssh-ed25519"), None);
    let server = MockServer::start().await;
    serve(
        &server,
        "GET",
        "users/someone",
        ok(json!({ "login": "someone", "id": 5, "type": "User" })),
    )
    .await;
    serve(&server, "GET", "user", ok(json!({ "login": "someone" }))).await;
    serve(
        &server,
        "GET",
        "user/repos",
        ok(json!([{ "id": 31, "name": "notes", "owner": { "login": "someone" } }])),
    )
    .await;
    serve(
        &server,
        "GET",
        "repos/someone/notes/keys",
        ok(json!([
            deploy_key(41, "deploy", "ssh-ed25519 AAAA", true),
            deploy_key(42, "old", "ssh-rsa BBBB", false),
        ])),
    )
    .await;
    let notes = r#"
        [deploy-keys.deploy]
        key = "ssh-ed25519   AAAA   me@host and more"
        read_only = true
    "#;
    let github = client(&account("someone", "", &[("notes", notes)]), &server);
    let listed = read(&github, &account("someone", "", &[("notes", notes)]))
        .await
        .expect("read");
    let keys: Vec<_> = held(&listed)
        .into_iter()
        .filter(|(name, _)| name.starts_with("deploy_key"))
        .collect();
    assert_eq!(
        keys,
        [
            (
                String::from("deploy_key/notes/deploy 41"),
                json!({ "key": "ssh-ed25519 AAAA", "read_only": true })
            ),
            (
                String::from("deploy_key/notes/old 42"),
                json!({ "key": "ssh-rsa BBBB", "read_only": false })
            ),
        ]
    );
    let key = Kind::DeployKey {
        repository: "notes".into(),
        title: "deploy".into(),
    };
    let held = json!("ssh-ed25519 AAAA");
    assert!(key.agrees(
        "key",
        Some(&held),
        &json!("ssh-ed25519   AAAA   me@host and more")
    ));
    assert!(!key.agrees("key", Some(&held), &json!("ssh-ed25519 BBBB")));
}

// Zero values and cleared strings are sent.
#[tokio::test(flavor = "multi_thread")]
async fn an_organizations_zero_values_are_sent() {
    let server = MockServer::start().await;
    serve_rest(&server, ok(json!({ "id": 7, "plan": { "name": "free" } }))).await;
    let github = client(&account("012-dev", "", &[]), &server);
    let organization = Kind::Organization;
    let fields = given(json!({
        "description": "",
        "blog": "",
        "has_repository_projects": false,
    }));
    let updated = github.update(&organization, &at("7"), &fields).await;
    assert!(updated.is_ok(), "{updated:?}");
    assert_eq!(
        calls(&server).await,
        [(
            String::from("PATCH orgs/012-dev"),
            json!({ "description": "", "blog": "", "has_repository_projects": false })
        )]
    );
}

// GitHub's `null` is `""` and `false`; the enterprise-only flag is not held off an
// enterprise plan.
#[tokio::test(flavor = "multi_thread")]
async fn an_organizations_null_fields_are_held_as_empty() {
    let server = MockServer::start().await;
    organization(
        &server,
        json!({
            "id": 7, "name": "012", "blog": null, "description": null, "billing_email": null,
            "members_can_create_repositories": null, "has_wiki": true,
            "plan": { "name": "free" },
        }),
        json!([]),
        json!([]),
    )
    .await;
    let default = "[organization]\nmembers_can_create_internal_repositories = true";
    let github = client(&account("012-dev", default, &[]), &server);
    let listed = read(&github, &account("012-dev", default, &[]))
        .await
        .expect("read");
    assert_eq!(
        held(&listed),
        [(
            String::from("organization 7"),
            json!({
                "name": "012",
                "billing_email": "",
                "blog": "",
                "description": "",
                "has_organization_projects": false,
                "has_repository_projects": false,
                "members_can_create_repositories": false,
                "members_can_create_public_repositories": false,
                "members_can_create_private_repositories": false,
            })
        )]
    );
    let organization = Kind::Organization;
    assert!(!organization.agrees("blog", None, &json!("")));
}

// A role is put, which invites a user who is not a member; a pending invitation is a
// membership; a delete cancels it, and one of a membership already gone is absent.
#[tokio::test(flavor = "multi_thread")]
async fn a_membership_is_put_with_its_role_and_deleted_or_cancelled() {
    let server = MockServer::start().await;
    serve(
        &server,
        "PUT",
        "orgs/012-dev/memberships/someone",
        ok(json!({ "state": "pending", "role": "admin" })),
    )
    .await;
    serve(
        &server,
        "DELETE",
        "orgs/012-dev/memberships/someone",
        ResponseTemplate::new(204),
    )
    .await;
    serve(
        &server,
        "DELETE",
        "orgs/012-dev/memberships/gone",
        refused(404, "Not Found"),
    )
    .await;
    serve(
        &server,
        "DELETE",
        "orgs/012-dev/memberships/owner",
        refused(403, "Must be an owner"),
    )
    .await;
    let github = client(&account("012-dev", "", &[]), &server);
    let fields = given(json!({ "role": "admin" }));
    for outcome in [
        github.create(&membership("someone"), &fields).await,
        github
            .update(&membership("someone"), &at("012-dev/someone"), &fields)
            .await,
    ] {
        let held = outcome.expect("put");
        assert_eq!(held.fields["role"], json!("admin"));
    }
    assert_eq!(
        calls(&server).await[0],
        (
            String::from("PUT orgs/012-dev/memberships/someone"),
            json!({ "role": "admin" })
        )
    );
    assert_eq!(
        github
            .delete(&membership("someone"), "012-dev/someone")
            .await,
        Ok(())
    );
    assert_eq!(
        github.delete(&membership("gone"), "012-dev/gone").await,
        Err(Failure::Absent(String::from("404: Not Found")))
    );
    assert!(matches!(
        github.delete(&membership("owner"), "012-dev/owner").await,
        Err(Failure::Refused(_))
    ));
}

// Members are listed by role, a declared user in the case the declaration spells, an
// undeclared one as GitHub does; a declared user in neither list with an invitation pending
// is held with the invited role, and one with neither is not listed.
#[tokio::test(flavor = "multi_thread")]
async fn members_are_matched_by_case_and_a_pending_invitation_is_a_member() {
    let server = MockServer::start().await;
    organization(
        &server,
        json!({ "id": 7 }),
        json!([{ "login": "boss" }]),
        json!([{ "login": "someone" }, { "login": "Other" }]),
    )
    .await;
    serve(
        &server,
        "GET",
        "orgs/012-dev/memberships/Invited",
        ok(json!({ "state": "pending", "role": "member" })),
    )
    .await;
    serve(
        &server,
        "GET",
        "orgs/012-dev/memberships/Absent",
        refused(404, "Not Found"),
    )
    .await;
    let default = r#"
        [members.Someone]
        role = "member"
        [members.Invited]
        role = "member"
        [members.Absent]
        role = "member"
    "#;
    let github = client(&account("012-dev", default, &[]), &server);
    let listed = read(&github, &account("012-dev", default, &[]))
        .await
        .expect("read");
    let members: Vec<_> = held(&listed)
        .into_iter()
        .filter(|(name, _)| name.starts_with("membership"))
        .collect();
    assert_eq!(
        members,
        [
            (
                String::from("membership/boss 012-dev/boss"),
                json!({ "role": "admin" })
            ),
            (
                String::from("membership/Someone 012-dev/Someone"),
                json!({ "role": "member" })
            ),
            (
                String::from("membership/Other 012-dev/Other"),
                json!({ "role": "member" })
            ),
            (
                String::from("membership/Invited 012-dev/Invited"),
                json!({ "role": "member" })
            ),
        ]
    );
}

// A list follows the `Link` header to its next page.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_follows_its_next_page() {
    let server = MockServer::start().await;
    let next = format!("{}/github/orgs/o/members?per_page=100&page=2", server.uri());
    Mock::given(method("GET"))
        .and(path("/github/orgs/o/members"))
        .and(query_param("page", "2"))
        .respond_with(ok(json!([{ "login": "second" }])))
        .mount(&server)
        .await;
    serve(
        &server,
        "GET",
        "orgs/o/members",
        ok(json!([{ "login": "first" }]))
            .insert_header("link", format!("<{next}>; rel=\"next\"").as_str()),
    )
    .await;
    let github = client(&account("o", "", &[]), &server);
    let (users, _): (Vec<UserAnswer>, _) = github.list("orgs/o/members").await.expect("listed");
    let logins: Vec<&str> = users.iter().map(|user| user.login.as_str()).collect();
    assert_eq!(logins, ["first", "second"]);
}

// The repositories of an owner that GitHub holds as a user are listed as the token's own, and
// one the locket declares with a description GitHub holds as `null` is held as `""`.
#[tokio::test(flavor = "multi_thread")]
async fn a_user_repositorys_null_description_is_held_as_empty() {
    let server = MockServer::start().await;
    serve(
        &server,
        "GET",
        "users/someone",
        ok(json!({ "login": "someone", "id": 5, "type": "User" })),
    )
    .await;
    serve(&server, "GET", "user", ok(json!({ "login": "someone" }))).await;
    serve(
        &server,
        "GET",
        "user/repos",
        ok(json!([{
            "id": 31, "name": "notes", "owner": { "login": "someone" },
            "description": null, "private": true, "has_issues": true,
        }])),
    )
    .await;
    let github = client(&account("someone", "", &[("notes", "")]), &server);
    let listed = read(&github, &account("someone", "", &[("notes", "")]))
        .await
        .expect("read");
    assert_eq!(
        held(&listed),
        [(
            String::from("repository/notes 31"),
            json!({ "description": "", "visibility": "private", "has_issues": true })
        )]
    );
}

// An owner GitHub spells with capitals, `Someone` for the account `someone`, lists its
// repositories.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_spelled_in_capitals_lists_its_repositories() {
    let server = MockServer::start().await;
    serve(
        &server,
        "GET",
        "users/someone",
        ok(json!({ "login": "Someone", "id": 5, "type": "User" })),
    )
    .await;
    serve(&server, "GET", "user", ok(json!({ "login": "Someone" }))).await;
    serve(
        &server,
        "GET",
        "user/repos",
        ok(json!([{
            "id": 31, "name": "notes", "owner": { "login": "Someone" },
            "description": "Notes", "visibility": "private",
        }])),
    )
    .await;
    let github = client(&account("someone", "", &[("notes", "")]), &server);
    let listed = read(&github, &account("someone", "", &[("notes", "")]))
        .await
        .expect("read");
    assert_eq!(
        held(&listed),
        [(
            String::from("repository/notes 31"),
            json!({ "description": "Notes", "visibility": "private" })
        )]
    );
}

// A 403 or 429 is a rate limit when it states a wait in `Retry-After`, or in
// `X-RateLimit-Reset` with none remaining, or says so in its message; one that states no wait
// is a minute, and a stated wait lies between a second and an hour. Any other answer is none.
#[test]
fn a_rate_limit_is_read_from_its_status_headers_and_message() {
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
    let server = MockServer::start().await;
    serve(
        &server,
        "PATCH",
        "repos/o/long",
        refused(403, "You have exceeded a secondary rate limit.")
            .insert_header("retry-after", "600"),
    )
    .await;
    let github = client(&account("o", "", &[]), &server);
    let fields = given(json!({ "has_wiki": true }));
    let outcome = github.update(&repository("long"), &at("1"), &fields).await;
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
        .and(path("/github/repos/o/short"))
        .respond_with(refused(429, "Slow down").insert_header("retry-after", "1"))
        .up_to_n_times(1)
        .mount(&waiting)
        .await;
    serve_rest(&waiting, ok(json!({ "id": 1, "name": "short" }))).await;
    let github = client(&account("o", "", &[]), &waiting);
    let started = Instant::now();
    let updated = github.update(&repository("short"), &at("1"), &fields).await;
    assert!(updated.is_ok(), "{updated:?}");
    assert!(started.elapsed() >= Duration::from_secs(1));
    let patches = calls(&waiting)
        .await
        .into_iter()
        .filter(|(call, _)| call == "PATCH repos/o/short")
        .count();
    assert_eq!(patches, 2);
}

// GitHub asks one second between writes of a token; the client's pace keeps the gap between
// two writes and holds no read.
#[tokio::test(flavor = "multi_thread")]
async fn writes_keep_the_gap_and_reads_do_not() {
    assert_eq!(WRITE_GAP, Duration::from_secs(1));
    let server = MockServer::start().await;
    serve_rest(&server, ok(json!({ "id": 1, "name": "r" }))).await;
    let gap = Duration::from_millis(400);
    let github = Client {
        pace: Pace::new(gap),
        ..client(&account("o", "", &[]), &server)
    };
    let fields = given(json!({ "has_wiki": true }));
    let started = Instant::now();
    for _ in 0..2 {
        let updated = github.update(&repository("r"), &at("1"), &fields).await;
        assert!(updated.is_ok(), "{updated:?}");
    }
    assert!(started.elapsed() >= gap, "{:?}", started.elapsed());

    let started = Instant::now();
    for _ in 0..3 {
        let read = github.fetch::<RepositoryAnswer>("repos/o/r").await;
        assert!(read.is_ok(), "{:?}", read.err());
    }
    assert!(started.elapsed() < gap, "{:?}", started.elapsed());
}

// A 422 states what it found wanting in its errors: a visibility already held is success
// whichever member says so, and any other is a refusal with every detail.
#[tokio::test(flavor = "multi_thread")]
async fn a_validation_answer_is_read_with_its_errors() {
    let held = MockServer::start().await;
    serve(
        &held,
        "PATCH",
        "repos/o/r",
        ResponseTemplate::new(422).set_body_json(json!({
            "message": "Validation Failed",
            "errors": [{
                "resource": "Repository", "code": "custom", "field": "visibility",
                "message": "Visibility is already private",
            }],
        })),
    )
    .await;
    serve(
        &held,
        "GET",
        "repos/o/r",
        ok(json!({ "id": 1, "name": "r", "visibility": "private" })),
    )
    .await;
    let github = client(&account("o", "", &[]), &held);
    let fields = given(json!({ "visibility": "private" }));
    let updated = github.update(&repository("r"), &at("1"), &fields).await;
    assert!(updated.is_ok(), "{updated:?}");

    let invalid = MockServer::start().await;
    serve(
        &invalid,
        "PATCH",
        "repos/o/r",
        ResponseTemplate::new(422).set_body_json(json!({
            "message": "Validation Failed",
            "errors": [
                { "resource": "Repository", "code": "custom", "field": "name",
                  "message": "name already exists on this account" },
                "plain",
                { "resource": "Repository", "code": "invalid", "field": "homepage" },
            ],
        })),
    )
    .await;
    let github = client(&account("o", "", &[]), &invalid);
    let fields = given(json!({ "has_wiki": true }));
    assert_eq!(
        github.update(&repository("r"), &at("1"), &fields).await,
        Err(Failure::Refused(String::from(
            "422: Validation Failed: name already exists on this account; plain; \
             homepage invalid"
        )))
    );
}

// GitHub's reference marks no body parameter of an organization's update required, so a lone
// field is sent alone, `billing_email` included only when it differs.
#[tokio::test(flavor = "multi_thread")]
async fn a_lone_organization_field_is_sent_alone() {
    let server = MockServer::start().await;
    serve_rest(&server, ok(json!({ "id": 7, "blog": "012.dev" }))).await;
    let github = client(&account("012-dev", "", &[]), &server);
    let updated = github
        .update(
            &Kind::Organization,
            &at("7"),
            &given(json!({ "blog": "012.dev" })),
        )
        .await
        .expect("updated");
    assert_eq!(updated.fields["blog"], json!("012.dev"));
    assert_eq!(
        calls(&server).await,
        [(
            String::from("PATCH orgs/012-dev"),
            json!({ "blog": "012.dev" })
        )]
    );
}

// A read reports the paths of the members of GitHub's answers that locket neither reads nor
// names as ignored; the members of the owner's lookups are not reported.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_reports_the_members_it_does_not_read() {
    let (repositories, unseen) = super::read::<Vec<RepositoryAnswer>>(json!([{
        "id": 1, "name": "r", "topics": [], "url": "u", "owner": { "login": "o" },
        "brand_new": true,
    }]))
    .expect("read");
    assert_eq!(repositories.len(), 1);
    assert_eq!(unseen.into_iter().collect::<Vec<_>>(), ["[].brand_new"]);

    let server = MockServer::start().await;
    serve(
        &server,
        "GET",
        "users/someone",
        ok(json!({ "login": "someone", "id": 5, "type": "User", "bio": "unread" })),
    )
    .await;
    serve(
        &server,
        "GET",
        "user",
        ok(json!({ "login": "someone", "bio": "x" })),
    )
    .await;
    serve(
        &server,
        "GET",
        "user/repos",
        ok(json!([{ "id": 31, "name": "notes", "topics": [], "fresh": 1 }])),
    )
    .await;
    serve(
        &server,
        "GET",
        "repos/someone/notes/keys",
        ok(json!([{
            "id": 41, "title": "k", "key": "ssh-ed25519 AAAA", "read_only": true,
            "verified": true, "last_used": null, "newer": 2,
        }])),
    )
    .await;
    let notes = "[deploy-keys.k]\nkey = \"ssh-ed25519 AAAA\"";
    let declared = account("someone", "", &[("notes", notes)]);
    let github = client(&declared, &server);
    let kinds: Vec<Kind> = declared
        .1
        .resources()
        .into_iter()
        .map(|(kind, _)| kind)
        .collect();
    let listing = github
        .read(&kinds.iter().collect::<Vec<_>>())
        .await
        .expect("read");
    assert_eq!(
        listing.unseen.into_iter().collect::<Vec<_>>(),
        ["[].fresh", "[].newer"]
    );
}

#[test]
fn an_owner_declares_its_settings_members_repositories_and_keys() {
    let default = r#"
        [organization]
        blog = "012.dev"

        [members.someone]
        role = "admin"

        [repository]
        visibility = "private"
        has_wiki = false
    "#;
    let website = r#"
        description = "012.dev"
        has_wiki = true

        [deploy-keys."deploy"]
        key = "ssh-ed25519 AAAA"
        read_only = true
    "#;
    let account = account("012-dev", default, &[("website", website)]);
    let lines: Vec<String> = account
        .1
        .resources()
        .iter()
        .map(|(kind, fields)| format!("{kind} {}", serde_json::to_string(fields).expect("json")))
        .collect();
    assert_eq!(
        lines,
        [
            r#"organization {"blog":"012.dev"}"#,
            r#"membership/someone {"role":"admin"}"#,
            r#"repository/website {"description":"012.dev","has_wiki":true,"visibility":"private"}"#,
            r#"deploy_key/website/deploy {"key":"ssh-ed25519 AAAA","read_only":true}"#,
        ]
    );
}

#[test]
fn a_field_github_does_not_take_is_refused() {
    for text in [
        "[repository]\nallow_merge_commit = true",
        "[organization]\nweb_commit_signoff_required = false",
        "[members.b]\nrole = \"owner\"",
        "[actions]\nenabled = true",
        "[repositories.notes]\nhas_discussions = false",
    ] {
        assert!(toml::from_str::<Owner>(text).is_err(), "{text}");
    }
    for text in [
        "has_discussions = false",
        "[deploy-keys.k]\nkey = \"x\"\ncomment = \"y\"",
    ] {
        assert!(toml::from_str::<RepositoryTable>(text).is_err(), "{text}");
    }
}
