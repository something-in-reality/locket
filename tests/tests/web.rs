//! The web: `site` reached by its name through a host of the locket's edge, open to the person
//! its `access` lists, whose token the declaration's issuer signed; the principal the kernel names
//! is the one the component sees.

use bytes::Bytes;
use http::header::{AUTHORIZATION, CONTENT_TYPE, HOST, LOCATION};
use http::{Method, Request, StatusCode};
use http_body_util::{BodyExt as _, Full};
use identity::SecretKey;
use identity::paseto::{self, Claims};
use kernel::test::{EPOCH, Locket};
use kernel::wire::HttpRequest;
use locket::declaration::{Access, Issuer, Wasi};
use locket::{Client as _, Event as _, Hash, Interface};
use tests::{applied, at, client, locket, start, wasm};
use verify::proofs::Proof;

/// The name `site` serves.
const NAME: &str = "proofs.example.org";

/// The person `site`'s `access` lists.
const ALICE: &str = "alice@example.org";

/// The key the declaration's issuer signs tokens with.
const ISSUER: [u8; 32] = [9; 32];

/// Returns a started locket of `one`, the store host, which runs `site` open to [`ALICE`] and
/// `reader`, a reader of the proofs; `two`, which runs `prover` and `edge`, whose world imports
/// `wasi:http/handler`; and `three`. Its declaration names [`ISSUER`]'s key.
async fn web() -> Locket {
    let builder = locket(9, &["one", "two", "three"])
        .component("site", wasm("site"), &["one"])
        .edit("site", |site| {
            site.names = vec![NAME.into()];
            site.access = vec![Access::Address(ALICE.into())];
        })
        .component("prover", wasm("prover"), &["two"]);
    let builder = client(builder, "edge", &["two"], &[]).edit("edge", |edge| {
        edge.world.wasi.insert(Wasi::HttpHandlerImport);
    });
    let locket = start(client(
        builder,
        "reader",
        &["one"],
        &[(Proof::TOPIC, Interface::Reader)],
    ))
    .await;
    let mut declaration = locket.declaration().clone();
    declaration.serial = 2;
    declaration.issuer = Some(Issuer {
        component: "authentication".into(),
        keys: vec![*SecretKey::from_bytes(&ISSUER).public().as_bytes()],
    });
    locket.declare(&declaration);
    applied(&locket, &["one", "two", "three"], 2).await;
    locket
}

/// Returns a token for `subject`, signed by `key`, valid for a year of the test's time.
fn token(key: [u8; 32], subject: &str) -> String {
    let issued = EPOCH.as_secs();
    let claims = Claims {
        subject: subject.into(),
        issued,
        expires: issued + 365 * 24 * 60 * 60,
    };
    paseto::sign(&SecretKey::from_bytes(&key), &claims)
}

/// Returns a request of `path` on [`NAME`], with `token` as its bearer token where there is one,
/// and a principal of its own, which the kernel replaces.
fn request(method: Method, path: &str, token: Option<&str>, body: &'static str) -> HttpRequest {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("http://{NAME}{path}"))
        .header(HOST, NAME)
        .header(locket::PRINCIPAL, "component:prover@two")
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded");
    if let Some(token) = token {
        request = request.header(AUTHORIZATION, format!("Bearer {token}"));
    }
    let body = Full::new(Bytes::from_static(body.as_bytes()))
        .map_err(|never| match never {})
        .boxed_unsync();
    request.body(body).expect("a request")
}

/// Returns the status, the `Location` and the text of the response to `request`, sent through
/// the host `host`.
async fn send(
    locket: &Locket,
    host: &str,
    request: HttpRequest,
) -> (StatusCode, Option<String>, String) {
    let response = locket.http(host, request).await;
    let status = response.status();
    let location = response
        .headers()
        .get(LOCATION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("the body reads")
        .to_bytes();
    let text = String::from_utf8(body.to_vec()).expect("a page is text");
    (status, location, text)
}

/// Returns the status and the text of the page `/` as `token`'s person sees it through `two`.
async fn index(locket: &Locket, token: Option<&str>) -> (StatusCode, String) {
    let (status, _, text) = send(locket, "two", request(Method::GET, "/", token, "")).await;
    (status, text)
}

#[tokio::test(start_paused = true)]
async fn a_name_open_to_an_address_refuses_a_request_with_no_token_of_the_issuer() {
    let locket = web().await;
    assert_eq!(index(&locket, None).await.0, StatusCode::UNAUTHORIZED);
    let forged = token([3; 32], ALICE);
    assert_eq!(
        index(&locket, Some(&forged)).await.0,
        StatusCode::UNAUTHORIZED
    );
    let bob = token(ISSUER, "bob@example.org");
    assert_eq!(index(&locket, Some(&bob)).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test(start_paused = true)]
async fn a_token_of_the_issuer_opens_the_name_and_the_component_sees_its_person() {
    let locket = web().await;
    let alice = token(ISSUER, ALICE);
    let (status, text) = index(&locket, Some(&alice)).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(
        text.contains("<code>person:alice@example.org</code>"),
        "{text}"
    );
    assert!(!text.contains("component:prover@two"), "{text}");
    assert!(text.contains("Nothing has been proved yet."), "{text}");
}

#[tokio::test(start_paused = true)]
async fn a_request_through_a_host_off_the_edge_is_refused() {
    let locket = web().await;
    let alice = token(ISSUER, ALICE);
    let (status, _, text) = send(
        &locket,
        "three",
        request(Method::GET, "/", Some(&alice), ""),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
}

#[tokio::test(start_paused = true)]
async fn the_form_asks_for_a_proof_and_the_page_lists_it() {
    let locket = web().await;
    let alice = token(ISSUER, ALICE);
    let form = request(
        Method::POST,
        "/prove",
        Some(&alice),
        "workload=sha-chain&steps=200",
    );
    let (status, location, text) = send(&locket, "two", form).await;
    assert_eq!(status, StatusCode::SEE_OTHER, "{text}");
    assert_eq!(location.as_deref(), Some("/"));

    let site = at("site", "one");
    let (_, text) = index(&locket, Some(&alice)).await;
    assert!(text.contains("<td>sha-chain</td><td>200</td>"), "{text}");
    assert!(text.contains(&format!("<code>{site}</code>")), "{text}");

    let reader = locket.host("one").native("reader");
    let record = reader
        .get::<Proof>(&"sha-chain".into())
        .await
        .expect("the proofs read");
    let record = record.expect("a proof of `sha-chain`");
    assert_eq!(record.author, at("prover", "two"));
    let proof = record.value.expect("a proof, not a removal");
    assert_eq!(proof.requester, site);
    assert_eq!(
        proof.transcript.hash,
        Hash::of(&verify::transcript("sha-chain", 200))
    );
}
