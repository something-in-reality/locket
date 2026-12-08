//! The link, each test named as the rule it states.
//!
//! The guests are built first, by `proofs/link/guests.sh`, and read from
//! `proofs/link/target/wasm32-wasip3/release`. The measurement prints with `--nocapture`, and is
//! taken alone:
//!
//! ```sh
//! proofs/link/guests.sh
//! nix/cg test --manifest-path proofs/link/Cargo.toml -- --nocapture
//! nix/cg test --manifest-path proofs/link/Cargo.toml -- --nocapture --ignored median
//! ```

use std::collections::BTreeMap;
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use iroh::{Endpoint, RelayMode};
use link::wire::Wire;
use link::{Error, Instance, Message, Pipe, Target, codec};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use wasmtime::Engine;
use wasmtime::component::types::{ComponentItem, Type};
use wasmtime::component::{Component, Val};

/// The package the site imports and the prover exports.
const PROVER: &str = "verify:prover/prover@1.0.0";

/// What the site exports to the tests.
const RUN: &str = "link:site/run";

/// The bytes each guest's memory grows to at most.
const MEMORY: usize = 4 << 20;

/// The bytes that flow each way in the streaming tests.
const FIVE_MIB: u64 = 5 << 20;

/// A size no test reaches before it cuts the connection.
const ENDLESS: u64 = 1 << 50;

/// The bytes that flow before a test cuts the connection.
const BEFORE_CUT: u64 = 1 << 20;

/// The engine every test shares, and each guest compiled once.
static ENGINE: LazyLock<Engine> = LazyLock::new(|| link::engine().expect("the engine"));
static COMPONENTS: LazyLock<Mutex<BTreeMap<String, Component>>> = LazyLock::new(Mutex::default);

/// `verify:prover/prover`'s `workload`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Workload {
    name: String,
    steps: u32,
    tags: Vec<String>,
    seed: Option<u64>,
}

/// `verify:prover/prover`'s `proof`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Proof {
    digest: Vec<u8>,
    took: u64,
}

/// `link:site/run`'s `tally`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Tally {
    proof: Proof,
    sent: u64,
    received: u64,
    intact: bool,
    ended: Result<(), Error>,
}

/// Returns the guest `name`, compiled.
fn component(name: &str) -> Component {
    let mut components = COMPONENTS.lock().expect("the cache's lock");
    let component = components.entry(name.to_owned()).or_insert_with(|| {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target/wasm32-wasip3/release")
            .join(format!("guest_{name}.wasm"));
        Component::from_file(&ENGINE, &path)
            .unwrap_or_else(|error| panic!("guest `{}`: {error:#}", path.display()))
    });
    component.clone()
}

/// Starts the prover, bounded to [`MEMORY`].
async fn prover() -> Arc<Instance> {
    let linker = link::linker(&ENGINE).expect("the linker");
    Instance::start("prover", &linker, &component("prover"), MEMORY)
        .await
        .expect("the prover starts")
}

/// Starts the site, bounded to [`MEMORY`], its import of [`PROVER`] linked to `prover`.
async fn site(prover: Arc<dyn Target>) -> Arc<Instance> {
    let site = component("site");
    let mut linker = link::linker(&ENGINE).expect("the linker");
    link::link(&mut linker, &site, PROVER, prover).expect("the site's import links");
    Instance::start("site", &linker, &site, MEMORY)
        .await
        .expect("the site starts")
}

/// The site's export to the tests, and what runs it.
struct Locket {
    run: Arc<dyn Target>,
    /// The prover's host's endpoint, where it is on a host of its own.
    prover_host: Option<Endpoint>,
    _instances: Vec<Arc<Instance>>,
    _wires: Vec<Arc<Wire>>,
}

/// Returns the site and the prover on one host.
async fn one_host() -> Locket {
    let prover = prover().await;
    let site = site(prover.export(PROVER).expect("the prover exports")).await;
    Locket {
        run: site.export(RUN).expect("the site exports `run`"),
        prover_host: None,
        _instances: vec![site, prover],
        _wires: Vec::new(),
    }
}

/// Returns an endpoint on loopback that `lookup` finds.
async fn endpoint(lookup: &MemoryLookup) -> Endpoint {
    let endpoint = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .expect("loopback is a bind address")
        .address_lookup(lookup.clone())
        .bind()
        .await
        .expect("the endpoint binds");
    lookup.add_endpoint_info(endpoint.addr());
    endpoint
}

/// Returns the site on one kernel and the prover on another, each on an iroh endpoint; the
/// bytes of the site's requests to the prover flow through `flow` where there is one.
async fn two_hosts(flow: Option<Arc<Flow>>) -> Locket {
    let lookup = MemoryLookup::new();
    let (one, two) = (endpoint(&lookup).await, endpoint(&lookup).await);
    let (wire_one, wire_two) = (Wire::new(one), Wire::new(two.clone()));
    let prover = prover().await;
    wire_two.serve("prover", PROVER, prover.export(PROVER).expect("the prover exports"));
    let mut remote = wire_one.target(two.id(), "prover", PROVER);
    if let Some(flow) = flow {
        remote = Arc::new(Watched {
            inner: remote,
            flow,
        });
    }
    let site = site(remote).await;
    Locket {
        run: site.export(RUN).expect("the site exports `run`"),
        prover_host: Some(two),
        _instances: vec![site, prover],
        _wires: vec![wire_one, wire_two],
    }
}

impl Locket {
    /// Asks the site's `function` with `params`, the postcard of its parameters' tuple.
    async fn ask<P: Serialize, R: DeserializeOwned>(&self, function: &str, params: &P) -> Result<R, Error> {
        let request = Message {
            bytes: postcard::to_allocvec(params).expect("the parameters encode"),
            streams: Vec::new(),
        };
        let response = self.run.call(function, request).await;
        let response = response.unwrap_or_else(|error| panic!("the site answers: {error}"));
        postcard::from_bytes(&response.bytes).expect("the response decodes")
    }

    /// Closes the prover's host's endpoint, which cuts every connection to it.
    async fn cut(&self) {
        let endpoint = self.prover_host.as_ref().expect("the prover is on a host of its own");
        endpoint.close().await;
    }
}

/// The bytes that have flowed through a [`Watched`] target: of its requests' streams, and of its
/// responses'.
#[derive(Default)]
struct Flow {
    sent: watch::Sender<u64>,
    received: watch::Sender<u64>,
}

impl Flow {
    /// Waits until `bytes` of `side` have flowed.
    async fn reached(side: &watch::Sender<u64>, bytes: u64) {
        let mut flowed = side.subscribe();
        flowed.wait_for(|flowed| *flowed >= bytes).await.expect("the flow is held");
    }
}

/// A target whose streams' bytes are counted as they flow.
struct Watched {
    inner: Arc<dyn Target>,
    flow: Arc<Flow>,
}

/// Returns `pipe`, adding each chunk it yields to `side`.
fn counted(pipe: Pipe, flow: Arc<Flow>, side: fn(&Flow) -> &watch::Sender<u64>) -> Pipe {
    Box::pin(pipe.inspect(move |chunk| {
        if let Ok(chunk) = chunk {
            side(&flow).send_modify(|flowed| *flowed += chunk.len() as u64);
        }
    }))
}

impl Target for Watched {
    fn call(&self, function: &str, request: Message) -> BoxFuture<'static, Result<Message, Error>> {
        let (inner, flow, function) = (self.inner.clone(), self.flow.clone(), function.to_owned());
        let streams = request.streams.into_iter();
        let streams = streams.map(|pipe| counted(pipe, flow.clone(), |flow| &flow.sent)).collect();
        let request = Message {
            bytes: request.bytes,
            streams,
        };
        Box::pin(async move {
            let response = inner.call(&function, request).await?;
            let streams = response.streams.into_iter();
            let streams = streams.map(|pipe| counted(pipe, flow.clone(), |flow| &flow.received));
            Ok(Message {
                bytes: response.bytes,
                streams: streams.collect(),
            })
        })
    }
}

/// Returns a workload whose every field holds a value.
fn workload(tags: &[&str]) -> Workload {
    Workload {
        name: "fold".into(),
        steps: 7,
        tags: tags.iter().map(|&tag| tag.to_owned()).collect(),
        seed: Some(0x0102_0304_0506_0708),
    }
}

/// Returns the digest the prover makes of `workload`.
fn digest(workload: &Workload) -> Vec<u8> {
    let mut digest = workload.name.as_bytes().to_vec();
    for tag in &workload.tags {
        digest.extend_from_slice(tag.as_bytes());
    }
    if let Some(seed) = workload.seed {
        digest.extend_from_slice(&seed.to_le_bytes());
    }
    digest
}

/// Awaits `future`, failing past `seconds`.
async fn within<T>(seconds: u64, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(seconds), future)
        .await
        .expect("in time")
}

/// Asks the site to check, and to prove over a kilobyte.
async fn requests_are_answered(locket: &Locket) {
    let proof = Proof {
        digest: b"x".to_vec(),
        took: 3,
    };
    let checked: Result<bool, Error> = locket.ask("check", &(proof,)).await;
    assert_eq!(checked, Ok(true));
    let workload = workload(&["a", "bc"]);
    let tally: Tally = within(10, locket.ask("prove", &(workload.clone(), 1024u64)))
        .await
        .expect("the prover proves");
    let proof = Proof {
        digest: digest(&workload),
        took: 7,
    };
    let expected = Tally {
        proof,
        sent: 1024,
        received: 1024,
        intact: true,
        ended: Ok(()),
    };
    assert_eq!(tally, expected);
}

/// Asks the site to prove over 5 MiB each way at once.
async fn streams_flow(locket: &Locket) {
    let tally: Tally = within(60, locket.ask("prove", &(workload(&[]), FIVE_MIB)))
        .await
        .expect("the prover proves");
    assert_eq!((tally.sent, tally.received), (FIVE_MIB, FIVE_MIB));
    assert!(tally.intact, "the transcript is the input, each byte plus one");
    assert_eq!(tally.ended, Ok(()));
}

/// Asks the site to prove over a kilobyte, its input ending `ok`, then `err(reject(..))`.
async fn ends_are_carried(locket: &Locket) {
    let clean: Tally = within(10, locket.ask("prove", &(workload(&[]), 1024u64)))
        .await
        .expect("the prover proves");
    assert_eq!((clean.received, clean.ended), (1024, Ok(())));
    // The prover ends its transcript as its input ended: what it received is what the site sees.
    let rejected: Tally = within(10, locket.ask("prove", &(workload(&["reject-input"]), 1024u64)))
        .await
        .expect("the prover proves");
    let expected = Err(Error::Reject("the site rejects its input".into()));
    assert_eq!((rejected.received, rejected.ended), (1024, expected));
}

/// Asks the site to prove a workload whose prover drops its transcript with `err(reject(..))`.
async fn a_rejected_end_is_seen(locket: &Locket) {
    let tally: Tally = within(10, locket.ask("prove", &(workload(&["reject"]), 1024u64)))
        .await
        .expect("the prover answers");
    let expected = Err(Error::Reject("the workload is rejected".into()));
    assert_eq!((tally.received, tally.ended), (0, expected));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_is_linked_from_types_alone_on_one_host() {
    requests_are_answered(&one_host().await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn streams_of_5_mib_flow_both_ways_at_once_each_guest_bounded_to_4_mib() {
    streams_flow(&one_host().await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_handler_that_traps_answers_retry() {
    let locket = one_host().await;
    let empty = Proof {
        digest: Vec::new(),
        took: 1,
    };
    let trapped: Result<bool, Error> = locket.ask("check", &(empty,)).await;
    assert!(matches!(trapped, Err(Error::Retry(_))), "{trapped:?}");
    let full = Proof {
        digest: b"x".to_vec(),
        took: 1,
    };
    let stopped: Result<bool, Error> = locket.ask("check", &(full,)).await;
    assert!(matches!(stopped, Err(Error::Retry(_))), "{stopped:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_and_streams_are_linked_across_two_kernels() {
    let locket = two_hosts(None).await;
    requests_are_answered(&locket).await;
    streams_flow(&locket).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_that_ends_clean_resolves_its_future_ok_in_the_receiving_guest() {
    ends_are_carried(&one_host().await).await;
    ends_are_carried(&two_hosts(None).await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_dropped_with_reject_is_seen_as_reject_by_the_callers_guest() {
    a_rejected_end_is_seen(&one_host().await).await;
    a_rejected_end_is_seen(&two_hosts(None).await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cut_connection_ends_the_streams_with_an_error_and_the_request_with_retry() {
    // Cut before the answer, once the site's input is in flight: the request is answered `retry`.
    let flow = Arc::new(Flow::default());
    let locket = Arc::new(two_hosts(Some(flow.clone())).await);
    let asking = locket.clone();
    let stalled = tokio::spawn(async move {
        asking
            .ask::<_, Tally>("prove", &(workload(&["stall"]), ENDLESS))
            .await
    });
    within(10, Flow::reached(&flow.sent, BEFORE_CUT)).await;
    locket.cut().await;
    let stalled = within(10, stalled).await.expect("the request ends");
    assert!(matches!(stalled, Err(Error::Retry(_))), "{stalled:?}");

    // Cut after the answer, once the site has read the transcript: each stream ends short, and
    // the transcript's future resolves `err(retry(..))` in the site.
    let flow = Arc::new(Flow::default());
    let locket = Arc::new(two_hosts(Some(flow.clone())).await);
    let asking = locket.clone();
    let proving = tokio::spawn(async move {
        asking
            .ask::<_, Tally>("prove", &(workload(&[]), ENDLESS))
            .await
    });
    within(10, Flow::reached(&flow.received, BEFORE_CUT)).await;
    locket.cut().await;
    let tally = within(10, proving)
        .await
        .expect("the request ends")
        .expect("the prover answered before the cut");
    assert!(tally.sent < ENDLESS && tally.received < ENDLESS, "{tally:?}");
    assert!(tally.received >= BEFORE_CUT && tally.intact, "{tally:?}");
    assert!(matches!(tally.ended, Err(Error::Retry(_))), "{tally:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bare_stream_is_carried_and_ends_as_its_pipe_ends() {
    let locket = one_host().await;
    let chunk = || Ok(bytes::Bytes::from_static(&[1; 1000]));
    let ends = [Ok(()), Err(Error::Retry("cut".into()))];
    for end in ends {
        let chunks = [chunk(), chunk(), chunk()].into_iter().chain(end.err().map(Err));
        let request = Message {
            bytes: postcard::to_allocvec(&((),)).expect("the parameters encode"),
            streams: vec![Box::pin(futures::stream::iter(chunks))],
        };
        let response = within(10, locket.run.call("count", request)).await;
        let response = response.expect("the site answers");
        let counted: Result<u64, Error> =
            postcard::from_bytes(&response.bytes).expect("the response decodes");
        assert_eq!(counted, Ok(3000));
    }
}

#[test]
fn values_cross_as_postcard_of_their_type() {
    let prover = component("prover").component_type();
    let Some(ComponentItem::ComponentInstance(interface)) =
        prover.get_export(&ENGINE, PROVER).map(|export| export.ty)
    else {
        panic!("the prover exports `{PROVER}`");
    };
    let Some(ComponentItem::Type(ty @ Type::Record(_))) =
        interface.get_export(&ENGINE, "workload").map(|export| export.ty)
    else {
        panic!("`{PROVER}` has the record `workload`");
    };
    for seed in [Some(u64::MAX - 1), None] {
        let workload = Workload {
            seed,
            ..workload(&["a", "", "ü"])
        };
        let tags = workload.tags.iter().cloned().map(Val::String).collect();
        let value = Val::Record(vec![
            ("name".into(), Val::String(workload.name.clone())),
            ("steps".into(), Val::U32(workload.steps)),
            ("tags".into(), Val::List(tags)),
            ("seed".into(), Val::Option(seed.map(|seed| Box::new(Val::U64(seed))))),
        ]);
        let mut bytes = Vec::new();
        codec::encode(
            std::slice::from_ref(&value),
            std::slice::from_ref(&ty),
            &mut bytes,
            &mut |_, _| panic!("a workload has no stream"),
        )
        .expect("a workload encodes");
        assert_eq!(postcard::from_bytes::<Workload>(&bytes), Ok(workload.clone()));
        assert_eq!(bytes, postcard::to_allocvec(&workload).expect("a workload encodes"));
        let decoded = codec::decode(&bytes, std::slice::from_ref(&ty), &mut |_| {
            panic!("a workload has no stream")
        });
        assert_eq!(decoded.expect("a workload decodes"), vec![value]);
    }
}

#[test]
fn a_package_whose_interface_has_a_resource_is_refused_when_it_is_linked() {
    let keys = Component::new(
        &ENGINE,
        r#"
        (component
          (import "verify:keys/keys@1.0.0" (instance
            (export "key" (type (sub resource)))
          ))
        )
        "#,
    )
    .expect("the component compiles");
    let mut linker = link::linker(&ENGINE).expect("the linker");
    let refusing: Arc<dyn Target> = Arc::new(Refusing);
    let linked = link::link(&mut linker, &keys, "verify:keys/keys@1.0.0", refusing);
    let error = linked.expect_err("a resource is refused");
    assert!(error.to_string().contains("resource"), "{error}");
}

/// A target that answers no request.
struct Refusing;

impl Target for Refusing {
    fn call(&self, _: &str, _: Message) -> BoxFuture<'static, Result<Message, Error>> {
        Box::pin(async { Err(Error::Reject("refused".into())) })
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement, taken alone"]
async fn median_check_on_one_host_and_across_two() {
    let proof = Proof {
        digest: b"x".to_vec(),
        took: 1,
    };
    for (place, locket) in [("one host", one_host().await), ("two hosts", two_hosts(None).await)] {
        let mut took: Vec<u64> = locket
            .ask("time-checks", &(proof.clone(), 10_000u32))
            .await
            .expect("the checks are answered");
        took.sort_unstable();
        let median = took[took.len() / 2];
        println!("check on {place}: median {:.1} µs over {}", median as f64 / 1e3, took.len());
    }
}
