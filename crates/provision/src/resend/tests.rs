//! Resend's domains against its API served on loopback, and a team's plan.

use secrecy::SecretString;
use serde_json::{Value as Json, json};
use wiremock::matchers::{
    body_partial_json, header, method, path, query_param, query_param_is_missing,
};
use wiremock::{Mock, MockServer, ResponseTemplate};

use declaration::dns;

use super::{Client, Domain, DomainState, File, Resend};
use crate::engine::{Accounts, Change, Context, Held, Kind, Known, Observed, plan};
use crate::http::Failure;

const TOKEN: &str = "re_test";

fn client(server: &MockServer) -> Client {
    Client::at(&SecretString::from(TOKEN), &server.uri())
}

/// The team `acme`, whose file is `file`, its client `client`.
fn team(file: &str, client: Result<Client, Failure>) -> Accounts<'static> {
    let file: File = toml::from_str(file).expect("a team's file");
    let mut accounts = Accounts::new(None);
    accounts
        .add::<Resend>("acme", file, client)
        .expect("the team");
    accounts
}

/// The file of a team that sends from `012.dev` in Ireland.
const IRELAND: &str = "[domains.\"012.dev\"]\nregion = \"eu-west-1\"\n";

/// Returns the domains the file of `accounts`' team declares, against `observed`.
fn desired(accounts: &Accounts<'_>, observed: &Observed) -> Vec<(dns::Domain, Known<DomainState>)> {
    let (_, file) = accounts.files::<Resend>().next().expect("the team");
    Domain::desired(&Context {
        account: "acme",
        file,
        accounts,
        observed,
    })
    .expect("declared")
}

/// The domain `012.dev` as Resend holds it in `region` with `status`.
fn held(region: &str, status: &str) -> Held<Domain> {
    Held {
        key: "012.dev".parse().expect("a name"),
        id: String::from("d-1"),
        state: DomainState {
            region: region.to_owned(),
            status: status.to_owned(),
            records: Vec::new(),
        },
    }
}

/// The domains of `accounts`' team as declared, one to a line: domain, then state.
fn shown(declared: &[(dns::Domain, Known<DomainState>)]) -> Vec<String> {
    declared
        .iter()
        .map(|(key, known)| match known {
            Known::Now(state) => {
                format!("{key} {}", serde_json::to_string(state).expect("a state"))
            }
            Known::After(address) => format!("{key} after {address}"),
        })
        .collect()
}

/// A domain as Resend answers a create: every field the SDK requires.
fn created(id: &str, name: &str) -> Json {
    json!({
        "id": id, "name": name, "status": "not_started", "region": "ap-northeast-1",
        "created_at": "2026-01-01 00:00:00.000000+00",
        "capabilities": { "sending": "enabled", "receiving": "disabled" },
        "records": [],
    })
}

/// A domain as an element of Resend's list holds it: each member its reference documents.
fn summary(id: &str, name: &str, status: &str) -> Json {
    json!({
        "id": id, "name": name, "status": status, "region": "eu-west-1",
        "created_at": "2026-01-01 00:00:00.000000+00",
        "open_tracking": true, "click_tracking": false,
        "capabilities": { "sending": "enabled", "receiving": "disabled" },
    })
}

/// A page of Resend's list of domains.
fn page(has_more: bool, data: &[Json]) -> Json {
    json!({ "object": "list", "has_more": has_more, "data": data })
}

/// The domain `012.dev` as Resend's single read answers it, with its `records`.
fn retrieved(status: &str, records: &Json) -> Json {
    let mut domain = summary("d-1", "012.dev", status);
    domain["object"] = json!("domain");
    domain["tracking_subdomain"] = json!("links");
    domain["records"] = records.clone();
    domain
}

/// The records of a domain: two verified, one pending and one not started.
fn records() -> Json {
    json!([
        { "record": "SPF", "name": "send", "type": "MX", "ttl": "Auto",
          "status": "verified", "value": "feedback-smtp.eu-west-1.amazonses.com",
          "priority": 10 },
        { "record": "SPF", "name": "send", "type": "TXT", "ttl": "Auto",
          "status": "verified", "value": "v=spf1 include:amazonses.com ~all" },
        { "record": "DKIM", "name": "resend._domainkey", "type": "TXT", "ttl": "Auto",
          "status": "pending", "value": "p=MIGfMA0GCSqGSIb3DQEBAQUAA4GN" },
    ])
}

/// Mounts the `list` Resend answers once, and the `domain` it answers the single read of
/// `d-1` with, once.
async fn serve(server: &MockServer, list: &Json, domain: &Json) {
    let bearer = format!("Bearer {TOKEN}");
    Mock::given(method("GET"))
        .and(path("/domains"))
        .and(header("authorization", bearer.as_str()))
        .and(query_param("limit", "100"))
        .and(query_param_is_missing("after"))
        .respond_with(ResponseTemplate::new(200).set_body_json(list))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/domains/d-1"))
        .and(header("authorization", bearer.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(domain))
        .expect(1)
        .mount(server)
        .await;
}

/// Returns the domain `012.dev` declared in Ireland, as the team's file states it.
fn declared() -> Vec<(dns::Domain, Known<DomainState>)> {
    desired(&team(IRELAND, Err(unread())), &Observed::default())
}

fn unread() -> Failure {
    Failure::Refused(String::from("unread"))
}

// A domain the team's file lists is declared in its region and verified; one Resend holds in a
// status that meets verification keeps that status and its records.
#[test]
fn a_domain_is_held_to_its_region_and_verified() {
    let accounts = team(IRELAND, Err(unread()));
    assert_eq!(
        shown(&desired(&accounts, &Observed::default())),
        [r#"012.dev {"region":"eu-west-1","status":"verified","records":[]}"#]
    );
    let partial = Observed::default().with("acme", vec![held("eu-west-1", "partially_failed")]);
    assert_eq!(
        shown(&desired(&accounts, &partial)),
        [r#"012.dev {"region":"eu-west-1","status":"partially_failed","records":[]}"#]
    );
    let failed = Observed::default().with("acme", vec![held("eu-west-1", "failed")]);
    assert_eq!(
        shown(&desired(&accounts, &failed)),
        [r#"012.dev {"region":"eu-west-1","status":"verified","records":[]}"#]
    );
}

// The region alone replaces a domain, with a new DKIM key; another change asks Resend to verify.
#[test]
fn only_the_region_replaces_a_domain() {
    let Held {
        key, state: held, ..
    } = held("eu-west-1", "failed");
    let verified = DomainState {
        status: String::from("verified"),
        ..held.clone()
    };
    let moved = DomainState {
        region: String::from("us-east-1"),
        ..verified.clone()
    };
    assert!(!Domain::replaces(&held, &verified));
    assert!(Domain::replaces(&held, &moved));
    assert_eq!(
        Domain::effect(&key, &held, Some(&moved)),
        Some("a new DKIM key")
    );
    assert_eq!(
        Domain::effect(&key, &held, Some(&verified)),
        Some("asks Resend to verify it")
    );
    assert_eq!(Domain::effect(&key, &held, None), None);
}

// A domain held verified, partially verified, partially failed or pending is planned unchanged;
// one failed, not started or in a status Resend does not name is asked to verify; one the file
// does not list is deleted.
#[test]
fn a_domain_in_a_held_status_is_unchanged_in_the_plan() {
    let accounts = team(IRELAND, Err(unread()));
    let change = |status: &str| {
        let observed = Observed::default().with("acme", vec![held("eu-west-1", status)]);
        let plan = plan(&accounts, &observed);
        plan.entries().first().map(|entry| entry.change.clone())
    };
    for status in [
        "verified",
        "partially_verified",
        "partially_failed",
        "pending",
    ] {
        assert_eq!(change(status), None, "{status}");
    }
    for status in ["not_started", "failed", "temporary_failure", "unheard_of"] {
        assert!(
            matches!(change(status), Some(Change::Update(_))),
            "{status}"
        );
    }
    let none = team("", Err(unread()));
    let observed = Observed::default().with("acme", vec![held("eu-west-1", "verified")]);
    let plan = plan(&none, &observed);
    assert!(matches!(plan.entries()[0].change, Change::Delete));
}

// One list, then the declared domain read singly: its region and status as Resend states them,
// including a status the SDK's `DomainStatus` lacks, and the records it requires; the team's
// other domain is held as the list names it, and every member Resend documents is read or
// ignored.
#[tokio::test(flavor = "multi_thread")]
async fn a_declared_domain_is_read_singly_after_the_list() {
    let server = MockServer::start().await;
    let list = page(
        false,
        &[
            summary("d-1", "012.dev", "temporary_failure"),
            summary("d-9", "other.dev", "verified"),
        ],
    );
    serve(&server, &list, &retrieved("temporary_failure", &records())).await;
    let listing = Domain::list(&client(&server), &declared())
        .await
        .expect("a read");
    assert!(listing.notes.is_empty(), "{:?}", listing.notes);
    let held: Vec<String> = (listing.held.iter())
        .map(|held| {
            let state = serde_json::to_string(&held.state).expect("a state");
            format!("{} #{} {state}", held.key, held.id)
        })
        .collect();
    assert_eq!(
        held,
        [
            r#"012.dev #d-1 {"region":"eu-west-1","status":"temporary_failure","records":[{"type":"MX","name":"send","value":"feedback-smtp.eu-west-1.amazonses.com","priority":10},{"type":"TXT","name":"send","value":"v=spf1 include:amazonses.com ~all"},{"type":"TXT","name":"resend._domainkey","value":"p=MIGfMA0GCSqGSIb3DQEBAQUAA4GN"}]}"#,
            r#"other.dev #d-9 {"region":"eu-west-1","status":"verified","records":[]}"#,
        ]
    );
}

// A member Resend does not name is noted, and a status it does not name is held as stated.
#[tokio::test(flavor = "multi_thread")]
async fn a_status_and_members_resend_adds_are_held_and_noted() {
    let server = MockServer::start().await;
    let mut element = summary("d-1", "012.dev", "unheard_of");
    element["flag"] = json!(true);
    let domain = retrieved(
        "unheard_of",
        &json!([{
            "record": "SPF", "name": "send", "type": "MX", "ttl": "Auto",
            "status": "unheard_of", "value": "feedback-smtp", "priority": 10, "weight": 1,
        }]),
    );
    serve(&server, &page(false, &[element]), &domain).await;
    let listing = Domain::list(&client(&server), &declared())
        .await
        .expect("a read");
    assert_eq!(
        listing.notes,
        ["returns unread fields: data[].flag, records[].weight"]
    );
    assert_eq!(listing.held[0].state.status, "unheard_of");
}

// A list that says more remain is followed by `after` its last domain, to its end; one that
// names none past the last read fails the read.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_with_more_is_followed_to_its_end() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/domains"))
        .and(query_param("limit", "100"))
        .and(query_param_is_missing("after"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(
            true,
            &[
                summary("d-8", "a.dev", "verified"),
                summary("d-9", "b.dev", "verified"),
            ],
        )))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/domains"))
        .and(query_param("limit", "100"))
        .and(query_param("after", "d-9"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(page(false, &[summary("d-1", "012.dev", "verified")])),
        )
        .expect(1)
        .mount(&server)
        .await;
    let listing = Domain::list(&client(&server), &[]).await.expect("a read");
    let ids: Vec<&str> = listing.held.iter().map(|held| held.id.as_str()).collect();
    assert_eq!(ids, ["d-8", "d-9", "d-1"]);

    let repeated = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/domains"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(page(true, &[summary("d-9", "b.dev", "verified")])),
        )
        .expect(2)
        .mount(&repeated)
        .await;
    let failed = Domain::list(&client(&repeated), &[]).await;
    assert!(matches!(failed, Err(Failure::Unknown(_))), "{failed:?}");
}

// A rate-limited list is repeated after the wait Resend names.
#[tokio::test(flavor = "multi_thread")]
async fn a_rate_limited_read_is_repeated() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/domains"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("ratelimit-reset", "0")
                .set_body_string("slow down"),
        )
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/domains"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(false, &[])))
        .expect(1)
        .mount(&server)
        .await;
    let listing = Domain::list(&client(&server), &[]).await.expect("a read");
    assert!(listing.held.is_empty());
}

/// The domain `012.dev` declared in Tokyo.
fn tokyo() -> DomainState {
    DomainState {
        region: String::from("ap-northeast-1"),
        status: String::from("verified"),
        records: Vec::new(),
    }
}

// A create names the domain and its region, then asks for verification once and returns it
// pending; a verification Resend declines leaves the create done, as Resend answered it.
#[tokio::test(flavor = "multi_thread")]
async fn a_create_sends_name_and_region_then_asks_to_verify() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/domains"))
        .and(body_partial_json(
            json!({ "name": "012.dev", "region": "ap-northeast-1" }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(created("d-1", "012.dev")))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/domains/d-1/verify"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "object": "domain", "id": "d-1" })),
        )
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/domains/d-1/verify"))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({
            "statusCode": 409, "name": "resource_locked", "message": "locked",
        })))
        .expect(1)
        .mount(&server)
        .await;
    let key: dns::Domain = "012.dev".parse().expect("a name");
    let client = client(&server);
    let created = Domain::create(&client, &key, &tokyo())
        .await
        .expect("created");
    assert_eq!(created.id, "d-1");
    assert_eq!(created.state.status, "pending");
    let declined = Domain::create(&client, &key, &tokyo())
        .await
        .expect("created");
    assert_eq!(declined.state.status, "not_started");
}

// A rate-limited verification is repeated after the wait Resend names, and the domain is then
// pending.
#[tokio::test(flavor = "multi_thread")]
async fn a_rate_limited_verification_is_repeated() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/domains/d-1/verify"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("ratelimit-reset", "0")
                .set_body_string("slow down"),
        )
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/domains/d-1/verify"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "object": "domain", "id": "d-1" })),
        )
        .expect(1)
        .mount(&server)
        .await;
    let updated = Domain::update(&client(&server), &held("eu-west-1", "failed"), &tokyo())
        .await
        .expect("asked");
    assert_eq!(updated.state.status, "pending");
}

// A 429 that names a quota is no rate limit a wait ends: it is asked once, and read as limited.
// A client error is a refusal with Resend's message, a domain Resend does not hold is absent, a
// server error is unknown, and a region Resend does not name is refused unsent.
#[tokio::test(flavor = "multi_thread")]
async fn errors_are_classified() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/domains"))
        .and(body_partial_json(json!({ "region": "us-east-1" })))
        .respond_with(ResponseTemplate::new(429).set_body_json(json!({
            "statusCode": 429, "name": "monthly_quota_exceeded",
            "message": "You have reached your monthly quota.",
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/domains"))
        .and(body_partial_json(json!({ "region": "ap-northeast-1" })))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "statusCode": 403, "name": "validation_error",
            "message": "The 012.dev domain has been registered already.",
        })))
        .mount(&server)
        .await;
    for (id, status, body) in [
        (
            "d-1",
            200,
            json!({ "object": "domain", "id": "d-1", "deleted": true }),
        ),
        (
            "d-2",
            500,
            json!({ "statusCode": 500, "name": "application_error", "message": "down" }),
        ),
        (
            "d-3",
            404,
            json!({ "statusCode": 404, "name": "not_found", "message": "Domain not found" }),
        ),
    ] {
        Mock::given(method("DELETE"))
            .and(path(format!("/domains/{id}")))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .mount(&server)
            .await;
    }
    let client = client(&server);
    let key: dns::Domain = "012.dev".parse().expect("a name");
    let virginia = DomainState {
        region: String::from("us-east-1"),
        ..tokyo()
    };
    assert_eq!(
        Domain::create(&client, &key, &virginia)
            .await
            .map(|held| held.id),
        Err(Failure::Limited {
            after: None,
            message: String::from("429: You have reached your monthly quota."),
        })
    );
    assert_eq!(
        Domain::create(&client, &key, &tokyo())
            .await
            .map(|held| held.id),
        Err(Failure::Refused(String::from(
            "403: The 012.dev domain has been registered already."
        )))
    );
    let mars = DomainState {
        region: String::from("mars-1"),
        ..tokyo()
    };
    let refused = Domain::create(&client, &key, &mars).await;
    assert!(matches!(refused, Err(Failure::Refused(_))), "{refused:?}");
    let at = |id: &str| Held {
        id: id.to_owned(),
        ..held("eu-west-1", "verified")
    };
    assert_eq!(Domain::delete(&client, &at("d-1")).await, Ok(()));
    assert_eq!(
        Domain::delete(&client, &at("d-2")).await,
        Err(Failure::Unknown(String::from("500: down")))
    );
    assert_eq!(
        Domain::delete(&client, &at("d-3")).await,
        Err(Failure::Absent(String::from("404: Domain not found")))
    );
}
