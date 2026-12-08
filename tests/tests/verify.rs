//! The verification tool on the test locket, each test named as the rule it states.
//!
//! `edge` runs `site`, `worker` runs `prover` and `notifier`, and `store` is the store host;
//! `log` and `blob` run on all three. Each example is declared with the memory, grants and
//! topics its `component.toml` states. The examples are built first, by `nix/gate`, and read
//! from `target/wasm32-wasip3/release`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use futures::future::BoxFuture;
use http::header::{AUTHORIZATION, CONTENT_TYPE, LOCATION};
use http::{HeaderMap, StatusCode};
use http_body_util::{BodyExt as _, Full};
use identity::SecretKey;
use identity::paseto::{self, Claims};
use iroh_blobs::api::proto::BlobStatus;
use kernel::Native;
use kernel::test::{EPOCH, Locket};
use locket::declaration::{Access, Declaration, Issuer, Setting, Use, World};
use locket::interface::HTTP_HANDLER;
use locket::mail::Message;
use locket::{Error, Event as _, Hash, Principal, native};
use log::{Offset, Put, Topic};
use manifest::Requirements;
use verify::Proof;
use wit_parser::{Resolve, WorldItem, WorldKey};

/// The host at the edge, which runs `site`.
const EDGE: &str = "edge";

/// The host that runs `prover` and `notifier`.
const WORKER: &str = "worker";

/// The store host.
const STORE: &str = "store";

/// The hosts.
const HOSTS: [&str; 3] = [EDGE, WORKER, STORE];

/// The test's own component, on [`EDGE`].
const TEST: &str = "test";

/// The name `site` serves.
const NAME: &str = "proofs.test";

/// The person the tests sign in.
const ALICE: &str = "alice@example.org";

/// A response: its status, its headers and its body.
type Answer = (StatusCode, HeaderMap, Bytes);

/// A test locket running the verification tool, and each host's `log`.
struct Test {
    locket: Locket,
    logs: BTreeMap<String, log::native::Component>,
    _directory: tempfile::TempDir,
}

/// The test's own component: it imports `wasi:http/handler`, as `reverse-proxy` does, and reads
/// the topics the tests assert on.
struct Edge;

impl Native for Edge {
    fn name(&self) -> &str {
        TEST
    }

    fn handle(
        &self,
        _: Principal,
        _: kernel::Message,
    ) -> BoxFuture<'static, locket::Result<kernel::Message>> {
        Box::pin(async { Err(Error::Reject("the test exports nothing".into())) })
    }

    fn apply(&self, _: Arc<Declaration>) {}
}

/// Returns the directory of the example `name`.
fn example(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../examples")
        .join(name)
}

/// Returns the file of the built example `name`.
fn wasm(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../target/wasm32-wasip3/release")
        .join(format!("{name}.wasm"))
}

/// Returns what the `component.toml` of the example `name` states.
fn requirements(name: &str) -> Requirements {
    let path = example(name).join(Requirements::FILE);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("`{}` does not read: {error}", path.display()));
    Requirements::parse(&text).unwrap_or_else(|error| panic!("`{name}`: {error}"))
}

/// Returns the key that signs the tokens the tests send.
fn issuer() -> SecretKey {
    SecretKey::from_bytes(&[10; 32])
}

/// Returns whether `interface` is of `wasi:cli`, `wasi:clocks` or `wasi:random`, at any version:
/// the kernel serves them to every component with no grant, and Rust's std imports them.
fn served(interface: &str) -> bool {
    ["wasi:cli/", "wasi:clocks/", "wasi:random/"]
        .iter()
        .any(|package| interface.starts_with(package))
}

/// Returns `notifier`'s settings.
fn settings() -> notifier::Settings {
    notifier::Settings {
        from: "proofs@example.org".into(),
        to: vec![ALICE.into()],
    }
}

/// Returns the milliseconds since the Unix epoch.
fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}

/// Returns `name` as a topic.
fn topic(name: &str) -> Topic {
    name.parse().expect("the contract's topics are topics")
}

/// Returns the proof of `steps` steps of `workload`, asked for by `requester`.
fn proved(workload: &str, steps: u32, requester: &Principal) -> Proof {
    Proof {
        workload: workload.into(),
        steps,
        transcript: format!("{workload}.bin"),
        requester: requester.to_string(),
    }
}

/// Returns the running verification tool, each host's collector sweeping each `collect` where
/// stated.
async fn built(collect: Option<Duration>) -> Test {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let logs: BTreeMap<String, log::native::Component> = HOSTS
        .iter()
        .map(|&host| {
            let log = log::native::Component::new(host, directory.path().join(host), now);
            (host.to_owned(), log)
        })
        .collect();
    let mut builder = Locket::builder().seed(10);
    for host in HOSTS {
        builder = builder.host(host);
    }
    let (made, held) = (logs.clone(), logs.clone());
    let edge = World {
        imports: vec![HTTP_HANDLER.into()],
        exports: Vec::new(),
    };
    let read = || BTreeSet::from([Use::Read]);
    let reads = BTreeMap::from([
        (Proof::TOPIC.to_owned(), read()),
        (Message::TOPIC.to_owned(), read()),
    ]);
    builder = builder
        .stores(&[STORE])
        .native(&HOSTS, native::log(), move |host: &str| made[host].clone())
        .native(&HOSTS, native::blob(), move |host: &str| {
            blob::Component::new(host, held[host].log())
        })
        .native(&[EDGE], edge, |_: &str| Edge)
        .edit(TEST, move |test| test.grants.topics = reads);
    for (name, host) in [("site", EDGE), ("prover", WORKER), ("notifier", WORKER)] {
        let requirements = requirements(name);
        for (topic, &keep) in &requirements.topics {
            builder = builder.topic(topic, keep);
        }
        builder = builder
            .component(name, wasm(name), &[host])
            .edit(name, move |component| {
                component.memory = requirements.memory;
                component.grants = requirements.grants;
            });
    }
    let notified = settings();
    builder = builder
        .edit("site", |site| {
            site.names = vec![NAME.into()];
            site.access = vec![Access::Public];
        })
        .edit("notifier", move |component| {
            component.settings = BTreeMap::from([
                (notifier::FROM.to_owned(), Setting::Value(notified.from)),
                (
                    notifier::TO.to_owned(),
                    Setting::Value(notified.to.join(",")),
                ),
            ]);
        });
    if let Some(every) = collect {
        builder = builder.collect(every);
    }
    let locket = builder.build().await;
    within(60, locket.running()).await;
    Test {
        locket,
        logs,
        _directory: directory,
    }
}

/// Awaits `future`, failing past `seconds`.
async fn within<T>(seconds: u64, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(seconds), future)
        .await
        .expect("in time")
}

/// Returns what `attempt` returns once it is `Ok`, trying again for a minute.
async fn until<T, E: Debug, F: Future<Output = Result<T, E>>>(mut attempt: impl FnMut() -> F) -> T {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        match attempt().await {
            Ok(value) => return value,
            Err(error) => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "still failing: {error:?}"
                );
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Returns what `read` returns once `holds` is true of it, reading again for a minute.
async fn once<T: Debug, F: Future<Output = T>>(
    mut read: impl FnMut() -> F,
    holds: impl Fn(&T) -> bool,
) -> T {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let read = read().await;
        if holds(&read) {
            return read;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "never held: {read:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

impl Test {
    /// Hands every host the declaration naming [`TEST`] its issuer, whose key is [`issuer`]'s.
    fn issue(&self) {
        let mut declaration = self.locket.declaration().clone();
        declaration.serial += 1;
        let keys = vec![*issuer().public().as_bytes()];
        declaration.issuer = Some(Issuer {
            component: TEST.into(),
            keys,
        });
        self.locket.declare(&declaration);
    }

    /// Returns a token of [`issuer`] that names `person`.
    fn token(person: &str) -> String {
        let issued = EPOCH.as_secs();
        let claims = Claims {
            subject: person.into(),
            issued,
            expires: issued + 3600,
        };
        paseto::sign(&issuer(), &claims)
    }

    /// Sends `request` with `body` to `site` from the edge, from `person` where one is named.
    async fn send(
        &self,
        request: http::request::Builder,
        body: Bytes,
        person: Option<&str>,
    ) -> Answer {
        let request = match person {
            Some(person) => {
                request.header(AUTHORIZATION, format!("Bearer {}", Test::token(person)))
            }
            None => request,
        };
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

    /// Gets the page `path`, from `person` where one is named.
    async fn get(&self, path: &str, person: Option<&str>) -> Answer {
        self.send(
            http::Request::get(format!("http://{NAME}{path}")),
            Bytes::new(),
            person,
        )
        .await
    }

    /// Asks through the form for `steps` steps of `workload`, from `person` where one is named.
    async fn prove(&self, workload: &str, steps: u32, person: Option<&str>) -> Answer {
        let request = http::Request::post(format!("http://{NAME}/prove"))
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded");
        let form = Bytes::from(format!("workload={workload}&steps={steps}"));
        self.send(request, form, person).await
    }

    /// Returns the newest proof of `workload` on `verify:proofs@1`.
    async fn proof(&self, workload: &str) -> Option<Proof> {
        let (log, topic) = (self.logs[EDGE].log(), topic(Proof::TOPIC));
        let event = until(|| log.get(TEST, &topic, workload)).await;
        let value = event.and_then(|event| event.value)?;
        Some(locket::decode(&value).expect("a proof is postcard of a `Proof`"))
    }

    /// Returns every message on `locket:mail@1`, in order.
    async fn mail(&self) -> Vec<Message> {
        let (log, topic) = (self.logs[EDGE].log(), topic(Message::TOPIC));
        let events = until(|| log.range(TEST, &topic, Offset::from(0), 256)).await;
        let value = |event: log::Event| event.value;
        let decode = |value: Vec<u8>| locket::decode(&value).expect("a message");
        events.into_iter().filter_map(value).map(decode).collect()
    }

    /// Removes the proof of `workload`, as `prover`.
    async fn remove(&self, workload: &str) {
        let log = self.logs[WORKER].log();
        let put = || Put {
            topic: topic(Proof::TOPIC),
            key: Some(workload.to_owned()),
            value: None,
            when: None,
        };
        until(|| log.append("prover", vec![put()])).await;
    }

    /// Returns whether the store of `host` holds the blob `hash` whole.
    async fn holds(&self, host: &str, hash: Hash) -> bool {
        let store = self.locket.host(host).store().expect("the kernel runs");
        let status = store
            .blobs()
            .status(iroh_blobs::Hash::from_bytes(hash.0))
            .await;
        matches!(status, Ok(BlobStatus::Complete { .. }))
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
        let store = self.locket.host(host).store().expect("the kernel runs");
        within(60, store.swept()).await;
        within(60, store.swept()).await;
    }
}

/// Returns the interfaces `world.wit` of the example `name` imports and exports, but those
/// [`served`] names.
fn stated(name: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut resolve = Resolve::default();
    let (package, _) = resolve.push_dir(example(name)).expect("the world resolves");
    let world = resolve
        .select_world(&[package], None)
        .expect("the package states one world");
    let world = &resolve.worlds[world];
    let interface = |(key, item): (&WorldKey, &WorldItem)| {
        matches!(item, WorldItem::Interface { .. }).then(|| resolve.name_world_key(key))
    };
    let unserved = |interface: &String| !served(interface);
    let imports = world
        .imports
        .iter()
        .filter_map(interface)
        .filter(unserved)
        .collect();
    let exports = world
        .exports
        .iter()
        .filter_map(interface)
        .filter(unserved)
        .collect();
    (imports, exports)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_proof_asked_for_through_the_site_is_published_on_its_topic_keyed_by_its_workload() {
    let test = built(None).await;
    let (status, headers, _) = test.prove("sha-chain", 100, None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers[LOCATION], "/");
    let proof = test.proof("sha-chain").await;
    assert_eq!(proof, Some(proved("sha-chain", 100, &Principal::Anonymous)));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_transcript_the_site_serves_is_the_prover_s_object_read_on_another_host_and_verifies() {
    let test = built(None).await;
    assert_eq!(
        test.prove("sha-chain", 300, None).await.0,
        StatusCode::SEE_OTHER
    );
    let (status, headers, transcript) = test.get("/transcript/sha-chain", None).await;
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
async fn the_site_names_the_person_the_kernel_proved_and_an_anonymous_request_has_none() {
    let test = built(None).await;
    test.issue();
    let alice = Principal::Person(ALICE.into());
    let (status, _, page) = test.get("/", Some(ALICE)).await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8_lossy(&page);
    assert!(
        page.contains("You are <code>person:alice@example.org</code>."),
        "{page}"
    );
    let (status, _, page) = test.get("/", None).await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8_lossy(&page);
    assert!(page.contains("You are <code>anonymous</code>."), "{page}");
    assert!(!page.contains("person:"), "{page}");
    assert_eq!(
        test.prove("mine", 10, Some(ALICE)).await.0,
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        test.prove("theirs", 10, None).await.0,
        StatusCode::SEE_OTHER
    );
    assert_eq!(test.proof("mine").await, Some(proved("mine", 10, &alice)));
    assert_eq!(
        test.proof("theirs").await,
        Some(proved("theirs", 10, &Principal::Anonymous))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_the_prover_rejects_is_a_page_for_the_person_and_publishes_nothing() {
    let test = built(None).await;
    let (status, headers, _) = test.prove("nothing", 0, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(headers[CONTENT_TYPE], "text/html; charset=utf-8");
    assert_eq!(test.proof("nothing").await, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn with_the_prover_s_host_cut_off_the_site_answers_an_error_and_proves_again_once_it_heals() {
    let test = built(None).await;
    let (edge, worker) = (test.locket.host(EDGE).id(), test.locket.host(WORKER).id());
    test.locket.network().partition(edge, worker);
    let (status, headers, _) = test.prove("cut", 10, None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(headers[CONTENT_TYPE], "text/html; charset=utf-8");
    assert_eq!(test.proof("cut").await, None);
    test.locket.network().heal(edge, worker);
    let healed = once(
        || test.prove("cut", 10, None),
        |answer| answer.0 == StatusCode::SEE_OTHER,
    );
    healed.await;
    assert_eq!(
        test.proof("cut").await,
        Some(proved("cut", 10, &Principal::Anonymous))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_notifier_publishes_one_message_for_each_proof_and_none_for_a_removal() {
    let test = built(None).await;
    for workload in ["a", "b"] {
        assert_eq!(
            test.prove(workload, 64, None).await.0,
            StatusCode::SEE_OTHER
        );
    }
    once(|| test.mail(), |mail| mail.len() >= 2).await;
    test.remove("a").await;
    assert_eq!(test.prove("c", 64, None).await.0, StatusCode::SEE_OTHER);
    let mail = once(|| test.mail(), |mail| mail.len() >= 3).await;
    let message =
        |workload| notifier::message(&settings(), &proved(workload, 64, &Principal::Anonymous));
    assert_eq!(mail, ["a", "b", "c"].map(message));
}

#[tokio::test(start_paused = true)]
async fn a_proof_proved_again_replaces_the_first_and_a_sweep_once_its_hold_lapses_removes_the_first_transcript()
 {
    let test = built(Some(Duration::from_millis(200))).await;
    assert_eq!(test.prove("w", 100, None).await.0, StatusCode::SEE_OTHER);
    let first = Hash::of(&verify::transcript("w", 100));
    test.pulled(STORE, first).await;
    assert_eq!(test.prove("w", 200, None).await.0, StatusCode::SEE_OTHER);
    let second = Hash::of(&verify::transcript("w", 200));
    assert_eq!(
        test.proof("w").await,
        Some(proved("w", 200, &Principal::Anonymous))
    );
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
    let names = ["site", "prover", "notifier"];
    let mut builder = Locket::builder().host(EDGE);
    for name in names {
        builder = builder.component(name, wasm(name), &[]);
    }
    let locket = builder.build().await;
    let unserved = |interfaces: &[String]| -> BTreeSet<String> {
        interfaces
            .iter()
            .filter(|interface| !served(interface))
            .cloned()
            .collect()
    };
    for name in names {
        let built = &locket.declaration().components[name].world;
        let built = (unserved(&built.imports), unserved(&built.exports));
        assert_eq!(
            built,
            stated(name),
            "`{name}`: the built component, then its world.wit"
        );
    }
}
