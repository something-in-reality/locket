//! The verification tool on the test locket, each test named as the rule it states.
//!
//! `edge` runs `site`, `worker` runs `prover`, and `store` is the store host; `log` and `blob` run
//! on all three. Each example is declared with the memory, grants and topics its `component.toml`
//! states. The examples are built first, by `nix/gate`, and read from
//! `target/wasm32-wasip3/release`.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use bytes::Bytes;
use common::{Natives, Probe, TEST, example, once, place, within, worlds};
use http::header::{CONTENT_TYPE, LOCATION};
use http::{HeaderMap, StatusCode};
use http_body_util::{BodyExt as _, Full};
use kernel::test::Locket;
use schema::declaration::{Use, World};
use schema::interface::HTTP_HANDLER;
use schema::{Event as _, Hash};
use verify::Proof;

/// The host at the edge, which runs `site`.
const EDGE: &str = "edge";

/// The host that runs `prover`.
const WORKER: &str = "worker";

/// The store host.
const STORE: &str = "store";

/// The hosts.
const HOSTS: [&str; 3] = [EDGE, WORKER, STORE];

/// The name `site` serves.
const NAME: &str = "proofs.test";

/// A response: its status, its headers and its body.
type Answer = (StatusCode, HeaderMap, Bytes);

/// A test locket running the verification tool.
type Test = common::Test;

/// Returns the proof of `steps` steps of `workload`.
fn proved(workload: &str, steps: u32) -> Proof {
    Proof {
        workload: workload.into(),
        steps,
        transcript: format!("{workload}.bin"),
    }
}

/// Returns the running verification tool, each host's collector sweeping each `collect` where
/// stated.
async fn built(collect: Option<Duration>) -> Test {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let natives = collect.map_or_else(Natives::default, Natives::sweeping);
    let mut builder = Locket::builder().seed(10);
    for host in HOSTS {
        builder = builder.host(host);
    }
    let edge = World {
        imports: vec![HTTP_HANDLER.into()],
        exports: Vec::new(),
    };
    let reads = BTreeMap::from([(Proof::TOPIC.to_owned(), BTreeSet::from([Use::Read]))]);
    builder = natives
        .add(builder.stores(&[STORE]), &HOSTS, directory.path())
        .native(&[EDGE], edge, |_, _| Probe)
        .edit(TEST, move |test| test.grants.topics = reads);
    for (name, host) in [("site", EDGE), ("prover", WORKER)] {
        builder = place(builder, name, &example(name), &[host], &[]);
    }
    builder = builder.edit("site", |site| site.names = vec![NAME.into()]);
    let locket = builder.build().await;
    within(60, locket.running()).await;
    Test::new(locket, &natives, directory, ())
}

impl Test {
    /// Sends `request` with `body` to `site` from the edge.
    async fn send(&self, request: http::request::Builder, body: Bytes) -> Answer {
        let body = Full::new(body)
            .map_err(|never| match never {})
            .boxed_unsync();
        let request = request.body(body).expect("the request is whole");
        let response = within(60, self.locket.http(EDGE, request)).await;
        let (parts, body) = response.into_parts();
        let body = within(60, body.collect())
            .await
            .expect("the body is read")
            .to_bytes();
        (parts.status, parts.headers, body)
    }

    /// Gets the page `path`.
    async fn get(&self, path: &str) -> Answer {
        let request = http::Request::get(format!("http://{NAME}{path}"));
        self.send(request, Bytes::new()).await
    }

    /// Asks through the form for `steps` steps of `workload`.
    async fn prove(&self, workload: &str, steps: u32) -> Answer {
        let request = http::Request::post(format!("http://{NAME}/prove"))
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded");
        let form = Bytes::from(format!("workload={workload}&steps={steps}"));
        self.send(request, form).await
    }

    /// Returns the newest proof of `workload` on `verify:proofs@1`.
    async fn proof(&self, workload: &str) -> Option<Proof> {
        let value = self.newest(&Proof::TOPIC, workload).await?;
        Some(schema::decode(&value).expect("a proof is postcard of a `Proof`"))
    }

    /// Returns whether the store of `host` holds the blob `hash` whole.
    async fn holds(&self, host: &str, hash: Hash) -> bool {
        let holds = self.blobs[host].holds(hash).await;
        holds.expect("the store answers")
    }

    /// Waits until the store of `host` holds the blob `hash` whole.
    async fn pulled(&self, host: &str, hash: Hash) {
        once(|| self.holds(host, hash), |held| *held).await;
    }

    /// Advances the paused clock past a day, so every hold lapses, and waits for two sweeps of
    /// the collector of `host`: the first removes the lapsed holds once it has marked, the
    /// second deletes what they held.
    async fn lapsed(&self, host: &str) {
        tokio::time::advance(Duration::from_secs(24 * 60 * 60 + 1)).await;
        within(60, self.blobs[host].swept()).await;
        within(60, self.blobs[host].swept()).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_proof_asked_for_through_the_site_is_published_on_its_topic_keyed_by_its_workload() {
    let test = built(None).await;
    let (status, headers, _) = test.prove("sha-chain", 100).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers[LOCATION], "/");
    let proof = test.proof("sha-chain").await;
    assert_eq!(proof, Some(proved("sha-chain", 100)));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_transcript_the_site_serves_is_the_prover_s_object_read_on_another_host_and_verifies() {
    let test = built(None).await;
    assert_eq!(test.prove("sha-chain", 300).await.0, StatusCode::SEE_OTHER);
    let (status, headers, transcript) = test.get("/transcript/sha-chain").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[CONTENT_TYPE], "application/octet-stream");
    assert_eq!(transcript, verify::transcript("sha-chain", 300));
    assert!(verify::verify("sha-chain", 300, &transcript));
    assert!(
        test.holds(EDGE, Hash::of(&transcript)).await,
        "read on the site's host"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_container_the_site_is_not_granted_is_refused_not_retried() {
    let test = built(None).await;
    assert_eq!(test.prove("sha-chain", 10).await.0, StatusCode::SEE_OTHER);
    let mut declaration = test.locket.declaration().clone();
    declaration.serial += 1;
    let site = declaration.components.get_mut("site").expect("the site");
    site.grants.containers.remove(&verify::TRANSCRIPTS);
    test.locket.declare(&declaration);
    let refused = once(
        || test.get("/transcript/sha-chain"),
        |answer| answer.0 == StatusCode::BAD_REQUEST,
    );
    let (_, headers, _) = refused.await;
    assert_eq!(headers[CONTENT_TYPE], "text/html; charset=utf-8");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_the_prover_rejects_is_a_page_for_the_person_and_publishes_nothing() {
    let test = built(None).await;
    let (status, headers, _) = test.prove("nothing", 0).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(headers[CONTENT_TYPE], "text/html; charset=utf-8");
    assert_eq!(test.proof("nothing").await, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn with_the_prover_s_host_cut_off_the_site_answers_an_error_and_proves_again_once_it_heals() {
    let test = built(None).await;
    let (edge, worker) = (test.locket.host(EDGE).id(), test.locket.host(WORKER).id());
    test.locket.network().partition(edge, worker);
    let (status, headers, _) = test.prove("cut", 10).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(headers[CONTENT_TYPE], "text/html; charset=utf-8");
    assert_eq!(test.proof("cut").await, None);
    test.locket.network().heal(edge, worker);
    let healed = once(
        || test.prove("cut", 10),
        |answer| answer.0 == StatusCode::SEE_OTHER,
    );
    healed.await;
    assert_eq!(test.proof("cut").await, Some(proved("cut", 10)));
}

#[tokio::test(start_paused = true)]
async fn a_proof_proved_again_replaces_the_first_and_a_sweep_once_its_hold_lapses_removes_the_first_transcript()
 {
    let test = built(Some(Duration::from_millis(200))).await;
    assert_eq!(test.prove("w", 100).await.0, StatusCode::SEE_OTHER);
    let first = Hash::of(&verify::transcript("w", 100));
    test.pulled(STORE, first).await;
    assert_eq!(test.prove("w", 200).await.0, StatusCode::SEE_OTHER);
    let second = Hash::of(&verify::transcript("w", 200));
    assert_eq!(test.proof("w").await, Some(proved("w", 200)));
    test.pulled(STORE, second).await;
    test.lapsed(STORE).await;
    assert!(
        !test.holds(STORE, first).await,
        "the first transcript, which no event names"
    );
    assert!(
        test.holds(STORE, second).await,
        "the transcript the proof names"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn each_built_component_imports_and_exports_exactly_what_its_world_wit_states_beside_what_every_component_is_served()
 {
    let names = ["site", "prover"];
    worlds(&names.map(|name| (name, example(name)))).await;
}
