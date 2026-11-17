//! Passes against recorded Cloudflare API exchanges, served by wiremock. Each exchange answers
//! once, in order, so a request the pass repeats or skips fails the test.

use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use secrecy::{ExposeSecret, SecretSlice, SecretString};
use serde_json::{Value, json};
use uuid::Uuid;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::declaration::tests::directory;
use crate::{Declaration, Error, Mode, Tunnel};

const ACCOUNT: &str = "0123456789abcdef0123456789abcdef";
const ZONE: &str = "023e105f4ecef8ad9ca31a8372d0c353";
const TUNNEL: Uuid = Uuid::from_u128(0xf70ff985_a4ef_4643_bbbc_4a0ed4fc8415);
/// The tunnel of another cluster served by the same account.
const FOREIGN: Uuid = Uuid::from_u128(0x0c1e0c1e_a4ef_4643_bbbc_4a0ed4fc8415);
const SECRET: [u8; 32] = [7; 32];
const SERVICE: &str = "http://127.0.0.1:8080";
const TIME: &str = "2026-11-17T00:00:00Z";

/// Returns the declaration: the account, and the zone `example.dev` with one MX record.
fn declaration() -> Declaration {
    let providers = directory(&[
        ("cloudflare/account.toml", &format!("id = \"{ACCOUNT}\"")),
        (
            "cloudflare/zones/example.dev.toml",
            r#"
            [records.mx]
            name = "example.dev"
            type = "MX"
            content = "mx.example.dev"
            priority = 1
            ttl = 3600
            "#,
        ),
    ]);
    Declaration::open(providers.path()).unwrap()
}

fn token() -> SecretString {
    SecretString::from("test-token")
}

/// Returns the tunnel `server` routing `hostnames` to [`SERVICE`].
fn tunnel(hostnames: &[&str]) -> Tunnel {
    Tunnel {
        name: "server".to_owned(),
        secret: SecretSlice::from(SECRET.to_vec()),
        service: SERVICE.to_owned(),
        hostnames: hostnames
            .iter()
            .map(|&hostname| hostname.to_owned())
            .collect(),
    }
}

fn tunnels_path() -> String {
    format!("/accounts/{ACCOUNT}/cfd_tunnel")
}

fn tunnel_path() -> String {
    format!("/accounts/{ACCOUNT}/cfd_tunnel/{TUNNEL}")
}

fn records_path() -> String {
    format!("/zones/{ZONE}/dns_records")
}

/// Returns a single result in Cloudflare's envelope.
fn single(result: Value) -> Value {
    json!({"success": true, "errors": [], "messages": [], "result": result})
}

/// Returns a list on one page in Cloudflare's envelope.
fn list(result: Value) -> Value {
    let count = result.as_array().map_or(0, Vec::len);
    json!({
        "success": true,
        "errors": [],
        "messages": [],
        "result": result,
        "result_info": {"page": 1, "per_page": 20, "count": count, "total_count": count},
    })
}

/// Returns the tunnel `server` as the API lists it.
fn tunnel_object() -> Value {
    json!({
        "id": TUNNEL,
        "account_tag": ACCOUNT,
        "name": "server",
        "config_src": "cloudflare",
        "remote_config": true,
        "status": "inactive",
        "tun_type": "cfd_tunnel",
        "created_at": TIME,
        "deleted_at": null,
        "connections": [],
    })
}

/// Returns the tunnel `other` of another cluster as the API lists it.
fn foreign_object() -> Value {
    let mut tunnel = tunnel_object();
    tunnel["id"] = json!(FOREIGN);
    tunnel["name"] = json!("other");
    tunnel
}

/// Returns the token of the tunnel `server` whose secret is `secret`.
fn tunnel_token(secret: &[u8]) -> Value {
    let token = json!({"a": ACCOUNT, "t": TUNNEL, "s": BASE64_STANDARD.encode(secret)});
    single(json!(BASE64_STANDARD.encode(token.to_string())))
}

/// Returns the tunnel's configuration routing `hostnames`, or the empty configuration of a new
/// tunnel for `None`.
fn configuration(hostnames: Option<&[&str]>) -> Value {
    let config = hostnames.map(|hostnames| {
        let rules = hostnames
            .iter()
            .map(|hostname| json!({"hostname": hostname, "service": SERVICE, "originRequest": {}}));
        json!({
            "ingress": rules
                .chain([json!({"service": "http_status:404", "originRequest": {}})])
                .collect::<Vec<_>>(),
            "originRequest": {},
        })
    });
    single(json!({
        "account_id": ACCOUNT,
        "tunnel_id": TUNNEL,
        "version": 1,
        "source": "cloudflare",
        "created_at": TIME,
        "config": config,
    }))
}

/// Returns the body of the configuration routing `hostnames` that the pass puts.
fn put_configuration(hostnames: &[&str]) -> Value {
    let rules = hostnames
        .iter()
        .map(|hostname| json!({"hostname": hostname, "service": SERVICE}));
    json!({"config": {"ingress": rules
        .chain([json!({"service": "http_status:404"})])
        .collect::<Vec<_>>()}})
}

/// Returns the zone `example.dev` as the API lists it.
fn zone() -> Value {
    json!({
        "id": ZONE,
        "name": "example.dev",
        "account": {"id": ACCOUNT, "name": "example"},
        "activated_on": TIME,
        "created_on": TIME,
        "modified_on": TIME,
        "development_mode": 0,
        "meta": {"cdn_only": false, "dns_only": false, "foundation_dns": false, "step": 2},
        "name_servers": ["ada.ns.cloudflare.com", "bob.ns.cloudflare.com"],
        "original_dnshost": null,
        "original_name_servers": null,
        "original_registrar": null,
        "owner": {"id": null, "name": null, "type": "user"},
        "plan": {"id": "0feeeeeeeeeeeeeeeeeeeeeeeeeeeeee", "name": "Free Website", "price": 0},
        "paused": false,
        "permissions": [],
        "status": "active",
        "type": "full",
    })
}

/// Returns a DNS record as the API lists it.
fn record(id: &str, kind: &str, name: &str, content: &str, extra: Value) -> Value {
    let mut record = json!({
        "id": id,
        "type": kind,
        "name": name,
        "content": content,
        "proxiable": true,
        "ttl": 1,
        "settings": {},
        "meta": {},
        "tags": [],
        "created_on": TIME,
        "modified_on": TIME,
    });
    record
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    record
}

/// Returns the declared MX record as the API holds it.
fn mx() -> Value {
    record(
        "a1",
        "MX",
        "example.dev",
        "mx.example.dev",
        json!({"priority": 1, "ttl": 3600, "proxied": false}),
    )
}

/// Returns the proxied CNAME of `hostname` to the tunnel, as the API holds it.
fn cname(id: &str, hostname: &str) -> Value {
    record(
        id,
        "CNAME",
        hostname,
        &format!("{TUNNEL}.cfargotunnel.com"),
        json!({"proxied": true}),
    )
}

/// Mounts `responses` to `verb` requests at `route`, each answering exactly one request, in order.
async fn exchanges<const N: usize>(
    server: &MockServer,
    verb: &str,
    route: &str,
    responses: [Value; N],
) {
    for (priority, response) in (1..).zip(responses) {
        Mock::given(method(verb))
            .and(path(route))
            .and(header("authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(response))
            .up_to_n_times(1)
            .with_priority(priority)
            .expect(1)
            .mount(server)
            .await;
    }
}

/// Mounts `response` to exactly one `verb` request at `route` carrying `body`.
async fn write(server: &MockServer, verb: &str, route: &str, body: Value, response: Value) {
    Mock::given(method(verb))
        .and(path(route))
        .and(header("authorization", "Bearer test-token"))
        .and(body_json(body))
        .respond_with(ResponseTemplate::new(200).set_body_json(response))
        .expect(1)
        .mount(server)
        .await;
}

/// Mounts the zone list and the tunnel's token, which every pass over the tunnel `server` reads.
async fn zone_and_token(server: &MockServer) {
    exchanges(server, "GET", "/zones", [list(json!([zone()]))]).await;
    exchanges(
        server,
        "GET",
        &format!("{}/token", tunnel_path()),
        [tunnel_token(&SECRET)],
    )
    .await;
}

#[tokio::test]
async fn a_first_pass_creates_the_tunnel_its_routes_and_a_cname() {
    let server = MockServer::start().await;
    let configuration_path = format!("{}/configurations", tunnel_path());
    exchanges(
        &server,
        "GET",
        &tunnels_path(),
        [list(json!([])), list(json!([tunnel_object()]))],
    )
    .await;
    write(
        &server,
        "POST",
        &tunnels_path(),
        json!({
            "name": "server",
            "config_src": "cloudflare",
            "tunnel_secret": BASE64_STANDARD.encode(SECRET),
        }),
        single(tunnel_object()),
    )
    .await;
    zone_and_token(&server).await;
    exchanges(
        &server,
        "GET",
        &configuration_path,
        [
            configuration(None),
            configuration(Some(&["status.example.dev"])),
        ],
    )
    .await;
    write(
        &server,
        "PUT",
        &configuration_path,
        put_configuration(&["status.example.dev"]),
        configuration(Some(&["status.example.dev"])),
    )
    .await;
    exchanges(
        &server,
        "GET",
        &records_path(),
        [
            list(json!([mx()])),
            list(json!([mx(), cname("c1", "status.example.dev")])),
        ],
    )
    .await;
    write(
        &server,
        "POST",
        &records_path(),
        json!({
            "type": "CNAME",
            "name": "status.example.dev",
            "content": format!("{TUNNEL}.cfargotunnel.com"),
            "proxied": true,
        }),
        single(cname("c1", "status.example.dev")),
    )
    .await;

    let report = declaration()
        .reconcile_at(
            &server.uri(),
            &token(),
            &tunnel(&["status.example.dev"]),
            Mode::Apply,
        )
        .await
        .unwrap();
    assert_eq!(
        report.changes,
        [
            "+ tunnel server",
            "~ tunnel_configuration server: config",
            "+ dns_record CNAME status.example.dev",
        ]
    );
    let credentials = report.credentials.unwrap();
    assert_eq!(
        (credentials.account_tag.as_str(), credentials.tunnel_id),
        (ACCOUNT, TUNNEL)
    );
    assert_eq!(credentials.tunnel_secret.expose_secret(), SECRET);
}

#[tokio::test]
async fn a_second_pass_over_the_resulting_state_plans_nothing_and_leaves_another_clusters_tunnel() {
    let server = MockServer::start().await;
    exchanges(
        &server,
        "GET",
        &tunnels_path(),
        [list(json!([foreign_object(), tunnel_object()]))],
    )
    .await;
    Mock::given(method("GET"))
        .and(path(format!("{}/{FOREIGN}/token", tunnels_path())))
        .respond_with(ResponseTemplate::new(200).set_body_json(tunnel_token(&[9; 32])))
        .expect(0)
        .named("the token of another cluster's tunnel")
        .mount(&server)
        .await;
    zone_and_token(&server).await;
    exchanges(
        &server,
        "GET",
        &format!("{}/configurations", tunnel_path()),
        [configuration(Some(&["status.example.dev"]))],
    )
    .await;
    exchanges(
        &server,
        "GET",
        &records_path(),
        [list(json!([mx(), cname("c1", "status.example.dev")]))],
    )
    .await;

    let report = declaration()
        .reconcile_at(
            &server.uri(),
            &token(),
            &tunnel(&["status.example.dev"]),
            Mode::Apply,
        )
        .await
        .unwrap();
    assert!(report.changes.is_empty(), "{report}");
    assert_eq!(report.credentials.unwrap().tunnel_id, TUNNEL);
}

#[tokio::test]
async fn a_pass_prunes_the_route_of_an_app_that_lost_its_domain() {
    let server = MockServer::start().await;
    let configuration_path = format!("{}/configurations", tunnel_path());
    exchanges(
        &server,
        "GET",
        &tunnels_path(),
        [list(json!([tunnel_object()]))],
    )
    .await;
    zone_and_token(&server).await;
    exchanges(
        &server,
        "GET",
        &configuration_path,
        [
            configuration(Some(&["old.example.dev", "status.example.dev"])),
            configuration(Some(&["status.example.dev"])),
        ],
    )
    .await;
    write(
        &server,
        "PUT",
        &configuration_path,
        put_configuration(&["status.example.dev"]),
        configuration(Some(&["status.example.dev"])),
    )
    .await;
    exchanges(
        &server,
        "GET",
        &records_path(),
        [
            list(json!([
                mx(),
                cname("c0", "old.example.dev"),
                cname("c1", "status.example.dev"),
            ])),
            list(json!([mx(), cname("c1", "status.example.dev")])),
        ],
    )
    .await;
    exchanges(
        &server,
        "DELETE",
        &format!("{}/c0", records_path()),
        [single(json!({"id": "c0"}))],
    )
    .await;

    let report = declaration()
        .reconcile_at(
            &server.uri(),
            &token(),
            &tunnel(&["status.example.dev"]),
            Mode::Apply,
        )
        .await
        .unwrap();
    assert_eq!(
        report.changes,
        [
            "~ tunnel_configuration server: config",
            "- dns_record CNAME old.example.dev",
        ]
    );
}

#[tokio::test]
async fn a_tunnel_whose_secret_differs_takes_the_callers_secret() {
    let server = MockServer::start().await;
    exchanges(
        &server,
        "GET",
        &tunnels_path(),
        [
            list(json!([tunnel_object()])),
            list(json!([tunnel_object()])),
        ],
    )
    .await;
    exchanges(
        &server,
        "GET",
        &format!("{}/token", tunnel_path()),
        [tunnel_token(&[9; 32]), tunnel_token(&SECRET)],
    )
    .await;
    write(
        &server,
        "PATCH",
        &tunnel_path(),
        json!({"name": "server", "tunnel_secret": BASE64_STANDARD.encode(SECRET)}),
        single(tunnel_object()),
    )
    .await;
    exchanges(
        &server,
        "GET",
        &format!("{}/configurations", tunnel_path()),
        [configuration(Some(&[]))],
    )
    .await;
    exchanges(&server, "GET", "/zones", [list(json!([zone()]))]).await;
    exchanges(&server, "GET", &records_path(), [list(json!([mx()]))]).await;

    let report = declaration()
        .reconcile_at(&server.uri(), &token(), &tunnel(&[]), Mode::Apply)
        .await
        .unwrap();
    assert_eq!(report.changes, ["~ tunnel server: tunnel_secret"]);
}

#[tokio::test]
async fn a_plan_reads_and_changes_nothing() {
    let server = MockServer::start().await;
    exchanges(&server, "GET", &tunnels_path(), [list(json!([]))]).await;
    exchanges(&server, "GET", "/zones", [list(json!([zone()]))]).await;
    exchanges(&server, "GET", &records_path(), [list(json!([mx()]))]).await;

    let report = declaration()
        .reconcile_at(
            &server.uri(),
            &token(),
            &tunnel(&["status.example.dev"]),
            Mode::Plan,
        )
        .await
        .unwrap();
    assert_eq!(report.to_string(), "+ tunnel server\n");
    assert!(report.credentials.is_none());
}

#[tokio::test]
async fn a_hostname_outside_every_zone_is_refused_before_any_request() {
    let server = MockServer::start().await;
    let error = declaration()
        .reconcile_at(
            &server.uri(),
            &token(),
            &tunnel(&["status.example.com"]),
            Mode::Apply,
        )
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Zone { hostname } if hostname == "status.example.com"));
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[test]
fn a_pass_is_send() {
    fn send<T: Send>(_: &T) {}
    let (declaration, token, tunnel) = (declaration(), token(), tunnel(&[]));
    send(&declaration.reconcile(&token, &tunnel, Mode::Plan));
}

#[tokio::test]
async fn a_refused_tunnel_request_carries_the_status_and_cloudflares_messages() {
    let server = MockServer::start().await;
    exchanges(&server, "GET", &tunnels_path(), [list(json!([]))]).await;
    Mock::given(method("POST"))
        .and(path(tunnels_path()))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "success": false,
            "errors": [{"code": 1013, "message": "tunnel_secret must be at least 32 bytes"}],
            "messages": [],
            "result": null,
        })))
        .expect(1)
        .mount(&server)
        .await;

    let error = declaration()
        .reconcile_at(&server.uri(), &token(), &tunnel(&[]), Mode::Apply)
        .await
        .unwrap_err();
    let source = std::error::Error::source(&error).unwrap().to_string();
    assert!(matches!(error, Error::Api { .. }), "{error}");
    assert!(source.contains("400"), "{source}");
    assert!(
        source.contains("tunnel_secret must be at least 32 bytes"),
        "{source}"
    );
}
