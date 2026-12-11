//! The verification tool on the canonical hosts: `site` on `cloud`, the edge, serves
//! `example.org`, and `prover` runs on `guest`. Each example is placed as an app, with the
//! grants and topics its `component.toml` states, and the tests ask `site` over TLS.

use std::path::PathBuf;

use bytes::Bytes;
use http::StatusCode;
use http::header::{CONTENT_TYPE, LOCATION};
use locket_test::Sim;
use schema::certificate::{Certificate, Key};
use schema::test::{CLOUD, GUEST, HOSTNAME};
use verify::{Proof, TRANSCRIPTS};

/// The canonical locket with the verification tool's two examples in place of its app.
const VERIFY: &str = r#"
[locket]
name = "test"

[hosts.laptop]
platform = "aarch64-darwin"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.guest]
platform = "aarch64-linux"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.cloud]
platform = "aarch64-linux"
roles = ["log", "object", "edge"]
modules = ["base"]
users = []

[apps.site]
source = "github:example/verify-site"
hosts = ["cloud"]
hostnames = ["example.org"]

[apps.prover]
source = "github:example/verify-prover"
hosts = ["guest"]
hostnames = []
"#;

/// Returns the proof of `steps` steps of `workload`.
fn proved(workload: &str, steps: u32) -> Proof {
    Proof {
        workload: workload.into(),
        steps,
        transcript: format!("{workload}.bin"),
    }
}

/// Returns the running verification tool, once the edge serves `example.org`.
async fn started() -> Sim {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let example = |name: &str| {
        let wasm = format!("target/wasm32-wasip3/release/{name}.wasm");
        (workspace.join("examples").join(name), workspace.join(wasm))
    };
    let (site, prover) = (example("site"), example("prover"));
    let sim = Sim::builder(VERIFY)
        .release(&["reverse-proxy"])
        .app("github:example/verify-site", site.0, site.1)
        .app("github:example/verify-prover", prover.0, prover.1)
        .start()
        .await;
    let key = Key {
        host: CLOUD,
        name: HOSTNAME.to_owned(),
    };
    sim.until(async || sim.newest::<Certificate>(&key).await?.chain)
        .await;
    sim
}

/// Gets the page `path` of `site`.
async fn get(sim: &Sim, path: &str) -> http::Response<Bytes> {
    let request = http::Request::get(format!("https://{HOSTNAME}{path}"));
    sim.https(request.body(Bytes::new()).expect("a request"))
        .await
}

/// Asks `site`, through its form, for `steps` steps of `workload`.
async fn prove(sim: &Sim, workload: &str, steps: u32) -> http::Response<Bytes> {
    let request = http::Request::post(format!("https://{HOSTNAME}/prove"))
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded");
    let form = Bytes::from(format!("workload={workload}&steps={steps}"));
    sim.https(request.body(form).expect("a request")).await
}

#[tokio::test(start_paused = true)]
async fn a_proof_asked_for_through_the_site_is_published_on_its_topic_keyed_by_its_workload() {
    let sim = started().await;
    let response = prove(&sim, "sha-chain", 100).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/");
    let key = "sha-chain".to_owned();
    let proof = sim.until(async || sim.newest::<Proof>(&key).await).await;
    assert_eq!(proof, proved("sha-chain", 100));
}

#[tokio::test(start_paused = true)]
async fn the_transcript_the_site_serves_is_the_prover_s_object_read_on_another_host_and_verifies() {
    let sim = started().await;
    assert_eq!(
        prove(&sim, "sha-chain", 300).await.status(),
        StatusCode::SEE_OTHER
    );
    let response = get(&sim, "/transcript/sha-chain").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[CONTENT_TYPE], "application/octet-stream");
    assert_eq!(response.body()[..], verify::transcript("sha-chain", 300));
    assert!(verify::verify("sha-chain", 300, response.body()));
}

#[tokio::test(start_paused = true)]
async fn a_container_the_site_is_not_granted_is_refused_not_retried() {
    let sim = started().await;
    assert_eq!(
        prove(&sim, "sha-chain", 10).await.status(),
        StatusCode::SEE_OTHER
    );
    sim.declare(|declaration| {
        let site = declaration.components.get_mut("site").expect("the site");
        site.grants.containers.remove(&TRANSCRIPTS);
    })
    .await;
    let refused = sim
        .until(async || {
            let response = get(&sim, "/transcript/sha-chain").await;
            (response.status() == StatusCode::BAD_REQUEST).then_some(response)
        })
        .await;
    assert_eq!(refused.headers()[CONTENT_TYPE], "text/html; charset=utf-8");
}

#[tokio::test(start_paused = true)]
async fn a_request_the_prover_rejects_is_a_page_for_the_person_and_publishes_nothing() {
    let sim = started().await;
    let response = prove(&sim, "nothing", 0).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(response.headers()[CONTENT_TYPE], "text/html; charset=utf-8");
    assert_eq!(sim.newest::<Proof>(&"nothing".to_owned()).await, None);
}

#[tokio::test(start_paused = true)]
async fn with_the_prover_s_host_cut_off_the_site_answers_an_error_and_proves_again_once_it_heals() {
    let sim = started().await;
    sim.partition(&CLOUD, &GUEST);
    let response = prove(&sim, "cut", 10).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()[CONTENT_TYPE], "text/html; charset=utf-8");
    assert_eq!(sim.newest::<Proof>(&"cut".to_owned()).await, None);
    sim.heal(&CLOUD, &GUEST);
    sim.until(async || {
        let response = prove(&sim, "cut", 10).await;
        (response.status() == StatusCode::SEE_OTHER).then_some(())
    })
    .await;
    let proof = sim.newest::<Proof>(&"cut".to_owned()).await;
    assert_eq!(proof, Some(proved("cut", 10)));
}
