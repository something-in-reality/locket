//! The web: `site` reached by its name through the kernel's routing of `wasi:http`, open to the
//! person its `access` lists, whose token an issuer of the declaration signed; the principal the
//! kernel names is the one the component sees.

use bytes::Bytes;
use http::header::{AUTHORIZATION, CONTENT_TYPE, HOST, LOCATION};
use http::{Request, Response, StatusCode};
use identity::SecretKey;
use identity::paseto::{self, Claims};
use kernel::test::{EPOCH, Locket};
use locket::declaration::Access;
use locket::{Client as _, Placement, Principal};
use tests::{locket, on, publish, start, wasm};
use verify::proofs::Proof;

/// The name `site` serves.
const NAME: &str = "proofs.example.org";

/// The person `site`'s `access` lists.
const ALICE: &str = "alice@example.org";

/// The key of the declaration's issuer.
const ISSUER: [u8; 32] = [9; 32];

/// Returns a started locket of `one`, which runs `site` open to [`ALICE`], and `two`, which runs
/// `prover`; its declaration lists [`ISSUER`].
async fn web() -> Locket {
    let builder = locket(9, &["one", "two"])
        .component("site", wasm("site"), on(&["one"]))
        .edit("site", |site| {
            site.names = vec![NAME.into()];
            site.access = vec![Access::Address(ALICE.into())];
        })
        .component("prover", wasm("prover"), on(&["two"]));
    let locket = start(builder).await;
    let mut declaration = locket.declaration().clone();
    let issuer = SecretKey::from_bytes(&ISSUER).public();
    declaration.issuers.push(*issuer.as_bytes());
    publish(&locket, &declaration).await;
    locket.running().await;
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
fn request(
    method: http::Method,
    path: &str,
    token: Option<&str>,
    body: &'static str,
) -> Request<Bytes> {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("http://{NAME}{path}"))
        .header(HOST, NAME)
        .header(locket::PRINCIPAL, "operator")
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded");
    if let Some(token) = token {
        request = request.header(AUTHORIZATION, format!("Bearer {token}"));
    }
    request
        .body(Bytes::from_static(body.as_bytes()))
        .expect("a request")
}

/// Returns the page `/` as `token`'s person sees it, from a component on `two`.
async fn index(locket: &Locket, token: Option<&str>) -> Response<Bytes> {
    locket
        .http("two", request(http::Method::GET, "/", token, ""))
        .await
}

/// Returns the text of `response`'s body.
fn text(response: &Response<Bytes>) -> &str {
    std::str::from_utf8(response.body()).expect("a page is text")
}

#[tokio::test(start_paused = true)]
async fn a_name_open_to_an_address_answers_401_to_a_request_with_no_token_of_an_issuer() {
    let locket = web().await;
    assert_eq!(
        index(&locket, None).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let forged = token([3; 32], ALICE);
    assert_eq!(
        index(&locket, Some(&forged)).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let bob = token(ISSUER, "bob@example.org");
    assert_eq!(
        index(&locket, Some(&bob)).await.status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test(start_paused = true)]
async fn a_token_signed_by_an_issuer_opens_the_name_and_the_component_sees_its_person() {
    let locket = web().await;
    let alice = token(ISSUER, ALICE);
    let page = index(&locket, Some(&alice)).await;
    assert_eq!(page.status(), StatusCode::OK);
    let text = text(&page);
    assert!(
        text.contains("<code>person:alice@example.org</code>"),
        "{text}"
    );
    assert!(!text.contains("<code>operator</code>"), "{text}");
    assert!(text.contains("Nothing has been proved yet."), "{text}");
}

#[tokio::test(start_paused = true)]
async fn the_form_asks_the_prover_and_the_page_lists_the_proof() {
    let locket = web().await;
    let alice = token(ISSUER, ALICE);
    let form = request(
        http::Method::POST,
        "/prove",
        Some(&alice),
        "workload=sha-chain&steps=200",
    );
    let answered = locket.http("two", form).await;
    assert_eq!(
        answered.status(),
        StatusCode::SEE_OTHER,
        "{}",
        text(&answered)
    );
    assert_eq!(
        answered
            .headers()
            .get(LOCATION)
            .map(|value| value.as_bytes()),
        Some(&b"/"[..])
    );

    let site = Principal::Component(Placement {
        component: "site".into(),
        host: "one".into(),
    });
    let page = index(&locket, Some(&alice)).await;
    let text = text(&page);
    assert!(text.contains("<td>sha-chain</td><td>200</td>"), "{text}");
    assert!(text.contains(&format!("<code>{site}</code>")), "{text}");

    let operator = locket.operator();
    let record = operator
        .get::<Proof>(&"sha-chain".into())
        .await
        .expect("the proofs read");
    let proof = record
        .and_then(|record| record.value)
        .expect("a proof of `sha-chain`");
    assert_eq!(proof.requester, site);
    let transcript = locket::blob::read(operator, &proof.transcript)
        .await
        .expect("the transcript reads");
    assert!(verify::verify("sha-chain", 200, &transcript));
}
