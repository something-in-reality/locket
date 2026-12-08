//! The kernel on the test locket, each test named as the rule it states.
//!
//! The components are built first, by `kernel/guests/build`, and read from
//! `kernel/guests/target/wasm32-wasip3/release`: `site` imports `verify:prover/prover`, which
//! `prover` exports, and `web` exports `wasi:http/handler`.

use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use http_body_util::{BodyExt as _, Empty};
use identity::SecretKey;
use identity::paseto::{self, Claims};
use iroh_blobs::api::proto::BlobStatus;
use kernel::test::{EPOCH, Locket};
use kernel::{Events, Kernel, Message, Native, State, Target};
use locket::declaration::{Access, Declaration, Issuer, Mode, Setting, Signed, World};
use locket::interface::{HTTP_HANDLER, KEYVALUE_STORE};
use locket::kernel::{Declare, Diagnostic, State as Running, Status};
use locket::native::{KERNEL, Request as _};
use locket::{Error, Event as _, Placement, Principal};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, oneshot};
use wasmtime::component::{
    Accessor, ComponentType, FutureReader, Lift, Linker, Lower, StreamReader,
};

/// The interface the site imports and the prover exports.
const PROVER: &str = "verify:prover/prover@1.0.0";

/// What the site exports to the tests.
const RUN: &str = "link:site/run";

/// The bytes each guest's memory grows to at most.
const MEMORY: u64 = 4 << 20;

/// The bytes that flow each way in the streaming tests.
const FIVE_MIB: u64 = 5 << 20;

/// A size no test reaches before it cuts the connection.
const ENDLESS: u64 = 1 << 50;

/// The bytes that flow before a test cuts the connection.
const BEFORE_CUT: u64 = 1 << 20;

/// `verify:prover/prover`'s `workload`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Workload {
    name: String,
    steps: u32,
    tags: Vec<String>,
    seed: Option<u64>,
}

/// `verify:prover/prover`'s `proof`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ComponentType, Lift, Lower)]
#[component(record)]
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

/// Returns the file of the guest `name`.
fn guest(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("guests/target/wasm32-wasip3/release")
        .join(format!("guest_{name}.wasm"))
}

/// Returns a locket of `hosts`, with the site on `site` and the prover on `prover` where it is
/// named, each bounded to [`MEMORY`]; joined by iroh where `iroh`.
async fn built(hosts: &[&str], site: &str, prover: Option<&str>, iroh: bool) -> Locket {
    let mut builder = Locket::builder().seed(3);
    for host in hosts {
        builder = builder.host(host);
    }
    if iroh {
        builder = builder.iroh();
    }
    builder = builder.component("site", guest("site"), &[site]);
    builder = builder.edit("site", |site| site.memory = MEMORY);
    if let Some(prover) = prover {
        builder = builder.component("prover", guest("prover"), &[prover]);
        builder = builder.edit("prover", |prover| prover.memory = MEMORY);
    }
    let locket = builder.build().await;
    within(60, locket.running()).await;
    locket
}

/// Returns the site's export to the tests, from the host `one`, where the site runs.
fn run(locket: &Locket) -> Arc<dyn Target> {
    let run = locket.host("one").export("test", "site", RUN, None);
    run.expect("the declaration states the site")
}

/// Asks `target`'s `function` with `params`, the postcard of its parameters' tuple.
async fn ask<P: Serialize, R: DeserializeOwned>(
    target: &dyn Target,
    function: &str,
    params: &P,
) -> Result<R, Error> {
    let response = target.call(function, Message::of(params)).await;
    let response = response.unwrap_or_else(|error| panic!("`{function}` answers: {error}"));
    postcard::from_bytes(&response.bytes).expect("the response decodes")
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
    digest.extend(workload.seed.iter().flat_map(|seed| seed.to_le_bytes()));
    digest
}

/// Returns a proof of `digest`.
fn proof(digest: &[u8]) -> Proof {
    Proof {
        digest: digest.to_vec(),
        took: 3,
    }
}

/// Awaits `future`, failing past `seconds`.
async fn within<T>(seconds: u64, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(seconds), future)
        .await
        .expect("in time")
}

/// Asks the site to check, and to prove over a kilobyte.
async fn requests_are_answered(run: &dyn Target) {
    let checked: Result<bool, Error> = ask(run, "check", &(proof(b"x"),)).await;
    assert_eq!(checked, Ok(true));
    let workload = workload(&["a", "bc"]);
    let tally: Tally = within(10, ask(run, "prove", &(workload.clone(), 1024u64)))
        .await
        .expect("the prover proves");
    let expected = Tally {
        proof: Proof {
            digest: digest(&workload),
            took: 7,
        },
        sent: 1024,
        received: 1024,
        intact: true,
        ended: Ok(()),
    };
    assert_eq!(tally, expected);
}

/// Asks the site to prove over 5 MiB each way at once.
async fn streams_flow(run: &dyn Target) {
    let tally: Tally = within(60, ask(run, "prove", &(workload(&[]), FIVE_MIB)))
        .await
        .expect("the prover proves");
    assert_eq!((tally.sent, tally.received), (FIVE_MIB, FIVE_MIB));
    assert!(
        tally.intact,
        "the transcript is the input, each byte plus one"
    );
    assert_eq!(tally.ended, Ok(()));
}

/// Asks the site to prove over a kilobyte, its input ending `ok`, then `err(reject(..))`.
async fn ends_are_carried(run: &dyn Target) {
    let clean: Tally = within(10, ask(run, "prove", &(workload(&[]), 1024u64)))
        .await
        .expect("the prover proves");
    assert_eq!((clean.received, clean.ended), (1024, Ok(())));
    let rejected: Tally = within(
        10,
        ask(run, "prove", &(workload(&["reject-input"]), 1024u64)),
    )
    .await
    .expect("the prover proves");
    assert_eq!(rejected.received, 1024);
    assert!(
        matches!(rejected.ended, Err(Error::Reject(_))),
        "{rejected:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_is_linked_from_types_alone_on_one_host() {
    let locket = built(&["one"], "one", Some("one"), false).await;
    requests_are_answered(&*run(&locket)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn streams_of_5_mib_flow_both_ways_at_once_each_guest_bounded_to_4_mib() {
    let locket = built(&["one"], "one", Some("one"), false).await;
    streams_flow(&*run(&locket)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_and_streams_are_linked_across_two_kernels() {
    let locket = built(&["one", "two"], "one", Some("two"), false).await;
    requests_are_answered(&*run(&locket)).await;
    streams_flow(&*run(&locket)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_and_streams_are_linked_across_two_kernels_on_iroh() {
    let locket = built(&["one", "two"], "one", Some("two"), true).await;
    requests_are_answered(&*run(&locket)).await;
    streams_flow(&*run(&locket)).await;
    ends_are_carried(&*run(&locket)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_that_ends_clean_resolves_its_future_ok_in_the_receiving_guest() {
    ends_are_carried(&*run(&built(&["one"], "one", Some("one"), false).await)).await;
    ends_are_carried(&*run(
        &built(&["one", "two"], "one", Some("two"), false).await
    ))
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_dropped_with_reject_is_seen_as_reject_by_the_callers_guest() {
    for locket in [
        built(&["one"], "one", Some("one"), false).await,
        built(&["one", "two"], "one", Some("two"), false).await,
    ] {
        let tally: Tally = within(
            10,
            ask(&*run(&locket), "prove", &(workload(&["reject"]), 1024u64)),
        )
        .await
        .expect("the prover answers");
        assert_eq!(tally.received, 0);
        assert!(matches!(tally.ended, Err(Error::Reject(_))), "{tally:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cut_connection_ends_the_streams_with_an_error_and_the_request_with_retry() {
    // Cut before the answer, once the site's input is in flight: the request is answered `retry`.
    let locket = built(&["one", "two"], "one", Some("two"), false).await;
    let (one, two) = (locket.host("one").id(), locket.host("two").id());
    let site = run(&locket);
    let stalled = tokio::spawn(async move {
        ask::<_, Tally>(&*site, "prove", &(workload(&["stall"]), ENDLESS)).await
    });
    within(10, locket.network().carried(BEFORE_CUT, 0)).await;
    locket.network().partition(one, two);
    let stalled = within(10, stalled).await.expect("the request ends");
    assert!(matches!(stalled, Err(Error::Retry(_))), "{stalled:?}");

    // Cut after the answer, once the site has read the transcript: each stream ends short, and
    // the transcript's future resolves `err(retry(..))` in the site.
    let locket = built(&["one", "two"], "one", Some("two"), false).await;
    let (one, two) = (locket.host("one").id(), locket.host("two").id());
    let site = run(&locket);
    let proving =
        tokio::spawn(
            async move { ask::<_, Tally>(&*site, "prove", &(workload(&[]), ENDLESS)).await },
        );
    within(10, locket.network().carried(0, BEFORE_CUT)).await;
    locket.network().partition(one, two);
    let tally = within(10, proving)
        .await
        .expect("the request ends")
        .expect("the prover answered before the cut");
    assert!(
        tally.sent < ENDLESS && tally.received >= BEFORE_CUT,
        "{tally:?}"
    );
    assert!(tally.intact, "{tally:?}");
    assert!(matches!(tally.ended, Err(Error::Retry(_))), "{tally:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bare_stream_is_carried_and_ends_as_its_pipe_ends() {
    let locket = built(&["one"], "one", Some("one"), false).await;
    let chunk = || Ok(Bytes::from_static(&[1; 1000]));
    for end in [Ok(()), Err(Error::Retry("cut".into()))] {
        let chunks = [chunk(), chunk(), chunk()]
            .into_iter()
            .chain(end.err().map(Err));
        let request = Message {
            bytes: postcard::to_allocvec(&((),)).expect("the parameters encode"),
            streams: vec![Box::pin(futures::stream::iter(chunks))],
        };
        let response = within(10, run(&locket).call("count", request)).await;
        let response = response.expect("the site answers");
        let counted: Result<u64, Error> =
            postcard::from_bytes(&response.bytes).expect("the response decodes");
        assert_eq!(counted, Ok(3000));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trapped_instance_is_restarted_and_its_requests_in_flight_are_answered_retry() {
    let locket = built(&["one"], "one", Some("one"), false).await;
    let site = run(&locket);
    let trapped: Result<bool, Error> = ask(&*site, "check", &(proof(b""),)).await;
    assert!(matches!(trapped, Err(Error::Retry(_))), "{trapped:?}");
    let restarted = async {
        loop {
            match ask::<_, bool>(&*site, "check", &(proof(b"x"),)).await {
                Ok(checked) => return checked,
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    };
    assert!(within(10, restarted).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_component_reaches_nothing_its_world_does_not_import() {
    let locket = Locket::builder()
        .host("one")
        .component("site", guest("site"), &["one"])
        .component("prover", guest("prover"), &["one"])
        .edit("site", |site| {
            site.world.imports.retain(|import| import != PROVER)
        })
        .build()
        .await;
    let refused = async {
        loop {
            let status = locket.host("one").status();
            if matches!(status.components.get("site"), Some(Running::Restarting(_))) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    within(30, refused).await;
    let checked = run(&locket)
        .call("check", Message::of(&(proof(b"x"),)))
        .await;
    assert!(matches!(checked, Err(Error::Retry(_))), "{checked:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_from_a_host_the_declaration_does_not_place_the_sender_on_is_refused() {
    let locket = built(&["one", "two", "three"], "one", Some("two"), false).await;
    for (host, admitted) in [("one", true), ("three", false)] {
        let prover = locket
            .host(host)
            .export("site", "prover", PROVER, Some("two"));
        let prover = prover.expect("the declaration states the prover");
        let checked = prover.call("check", Message::of(&(proof(b"x"),))).await;
        if admitted {
            assert!(checked.is_ok(), "{checked:?}");
        } else {
            assert!(matches!(checked, Err(Error::Reject(_))), "{checked:?}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_is_admitted_to_a_name_by_access_and_the_handler_reads_them_from_the_header() {
    let edge = World {
        imports: vec![HTTP_HANDLER.into()],
        exports: Vec::new(),
    };
    let locket = Locket::builder()
        .host("one")
        .host("two")
        .native(&["one"], edge, |_| Edge)
        .component("web", guest("web"), &["two"])
        .edit("web", |web| {
            web.names = vec!["web.test".into()];
            web.access = vec![Access::Address("alice@example.org".into())];
        })
        .build()
        .await;
    within(60, locket.running()).await;
    let issuer = SecretKey::from_bytes(&[7; 32]);
    let mut declaration: Declaration = locket.declaration().clone();
    declaration.serial = 2;
    declaration.issuer = Some(Issuer {
        component: "web".into(),
        keys: vec![*issuer.public().as_bytes()],
    });
    locket.declare(&declaration);
    let token = |subject: &str| {
        let now = EPOCH.as_secs();
        let claims = Claims {
            subject: subject.into(),
            issued: now,
            expires: now + 3600,
        };
        paseto::sign(&issuer, &claims)
    };
    let asked = |token: Option<String>| async {
        let mut request = http::Request::get("http://web.test/");
        if let Some(token) = token {
            request = request.header(http::header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let body = Empty::<Bytes>::new()
            .map_err(|never| match never {})
            .boxed_unsync();
        let request = request.body(body).expect("the request is whole");
        let response = within(10, locket.http("one", request)).await;
        let status = response.status();
        let body = response
            .into_body()
            .collect()
            .await
            .expect("the body is read")
            .to_bytes();
        (status, String::from_utf8_lossy(&body).into_owned())
    };
    let alice = asked(Some(token("alice@example.org"))).await;
    assert_eq!(
        alice,
        (http::StatusCode::OK, "person:alice@example.org".to_owned())
    );
    let (bob, _) = asked(Some(token("bob@example.org"))).await;
    assert_eq!(bob, http::StatusCode::FORBIDDEN);
    let (nobody, _) = asked(None).await;
    assert_eq!(nobody, http::StatusCode::UNAUTHORIZED);
}

/// A native component that imports `wasi:http/handler`, as `reverse-proxy` does.
struct Edge;

impl Native for Edge {
    fn name(&self) -> &str {
        "edge"
    }

    fn link(&self, _: &mut Linker<State>, _: &Placement, _: &Declaration) -> wasmtime::Result<()> {
        Ok(())
    }

    fn handle(&self, _: Principal, _: Message) -> BoxFuture<'static, locket::Result<Message>> {
        Box::pin(async { Err(Error::Reject("the edge exports nothing".into())) })
    }

    fn apply(&self, _: Arc<Declaration>) {}
}

/// `locket:component/types`'s `error`, as the native prover answers it.
#[derive(Debug, ComponentType, Lift, Lower)]
#[component(variant)]
enum Fail {
    /// It may be sent again.
    #[component(name = "retry")]
    Retry(String),
    /// It may not be sent again.
    #[component(name = "reject")]
    Reject(String),
}

/// `verify:prover/prover`'s `workload`, as the native prover lifts it.
#[derive(ComponentType, Lift, Lower)]
#[component(record)]
struct Lifted {
    name: String,
    steps: u32,
    tags: Vec<String>,
    seed: Option<u64>,
}

/// A stream and the future of how it ended.
type Ended = (StreamReader<u8>, FutureReader<Result<(), Fail>>);

/// `verify:prover/prover` in native code: it checks a proof as the guest does, and proves
/// nothing.
struct NativeProver;

impl Native for NativeProver {
    fn name(&self) -> &str {
        "prover"
    }

    fn link(
        &self,
        linker: &mut Linker<State>,
        _: &Placement,
        _: &Declaration,
    ) -> wasmtime::Result<()> {
        let mut prover = linker.instance(PROVER)?;
        prover.func_wrap_concurrent("check", |_, (proof,): (Proof,)| {
            Box::pin(async move { Ok((Ok::<bool, Fail>(proof.took > 0),)) })
        })?;
        prover.func_wrap_concurrent(
            "prove",
            |accessor: &Accessor<State>, (_, (mut input, mut ended)): (Lifted, Ended)| {
                Box::pin(async move {
                    input.close_with(accessor)?;
                    ended.close_with(accessor)?;
                    let refused = Fail::Reject("the native prover proves nothing".into());
                    Ok((Err::<(Proof, Ended), Fail>(refused),))
                })
            },
        )
    }

    fn handle(&self, _: Principal, _: Message) -> BoxFuture<'static, locket::Result<Message>> {
        Box::pin(async {
            Err(Error::Reject(
                "the prover is reached through its interface".into(),
            ))
        })
    }

    fn apply(&self, _: Arc<Declaration>) {}
}

#[tokio::test(flavor = "multi_thread")]
async fn a_native_components_interface_is_linked_like_any_other_and_a_caller_cannot_tell() {
    let world = World {
        imports: Vec::new(),
        exports: vec![PROVER.into()],
    };
    let native = Locket::builder()
        .host("one")
        .component("site", guest("site"), &["one"])
        .native(&["one"], world, |_| NativeProver)
        .build()
        .await;
    within(60, native.running()).await;
    let wasm = built(&["one"], "one", Some("one"), false).await;
    for locket in [&native, &wasm] {
        let checked: Result<bool, Error> = ask(&*run(locket), "check", &(proof(b"x"),)).await;
        assert_eq!(checked, Ok(true));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_identical_declaration_handed_again_changes_nothing_and_a_lower_serial_is_refused() {
    let locket = built(&["one", "two"], "one", Some("two"), false).await;
    let two = locket.host("two");
    let held = two.declaration().expect("`two` applies the declaration");
    assert_eq!(two.declare(locket.sign(locket.declaration())), Ok(()));
    let after = two.declaration().expect("`two` applies the declaration");
    assert!(
        Arc::ptr_eq(&held, &after),
        "the declaration is applied once"
    );
    let mut newer = locket.declaration().clone();
    newer.serial = 2;
    let mut forged = locket.sign(&newer);
    forged.signature[0] ^= 1;
    assert!(matches!(two.declare(forged), Err(Error::Reject(_))));
    let kernel = locket
        .host("one")
        .export(KERNEL, KERNEL, Declare::INTERFACE, Some("two"));
    let kernel = kernel.expect("the declaration states the kernel");
    let declared = kernel
        .call("", Message::of(&Declare(locket.sign(&newer))))
        .await;
    assert!(declared.is_ok(), "{declared:?}");
    assert_eq!(two.status().serial, Some(2));
    let older = two.declare(locket.sign(locket.declaration()));
    assert!(matches!(older, Err(Error::Reject(_))), "{older:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_undeclared_host_applies_the_declaration_a_peer_hands_it() {
    let locket = Locket::builder()
        .host("one")
        .undeclared("two")
        .build()
        .await;
    let two = locket.host("two");
    assert_eq!(two.status().serial, None);
    let kernel = locket
        .host("one")
        .export(KERNEL, KERNEL, Declare::INTERFACE, Some("two"));
    let kernel = kernel.expect("the declaration states the kernel");
    let declared = kernel
        .call("", Message::of(&Declare(locket.sign(locket.declaration()))))
        .await;
    assert!(declared.is_ok(), "{declared:?}");
    assert_eq!(two.status().serial, Some(1));
}

/// An event set on a topic: its topic, its key and its value.
type Set = (String, Option<String>, Option<Vec<u8>>);

/// A log in memory: each event set, in order, and each told to the watchers of its topic.
#[derive(Clone)]
struct Log {
    events: Arc<Mutex<Vec<Set>>>,
    changes: broadcast::Sender<Set>,
}

impl Log {
    fn new() -> Log {
        Log {
            events: Arc::default(),
            changes: broadcast::Sender::new(1024),
        }
    }

    /// Waits until a value set on `topic` holds as `holds` states.
    async fn published(&self, topic: &str, holds: impl Fn(&[u8]) -> bool) {
        loop {
            let events = self.events.lock().expect("the log's lock").clone();
            let mut values = events.iter().filter(|(on, _, _)| on == topic);
            if values.any(|(_, _, value)| value.as_deref().is_some_and(&holds)) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

impl Events for Log {
    fn set(
        &self,
        _: &str,
        topic: &str,
        key: Option<&str>,
        value: Option<Vec<u8>>,
    ) -> BoxFuture<'static, locket::Result<()>> {
        let set = (topic.to_owned(), key.map(str::to_owned), value);
        self.events
            .lock()
            .expect("the log's lock")
            .push(set.clone());
        drop(self.changes.send(set));
        Box::pin(async { Ok(()) })
    }

    fn get(
        &self,
        _: &str,
        topic: &str,
        key: Option<&str>,
    ) -> BoxFuture<'static, locket::Result<Option<Vec<u8>>>> {
        let events = self.events.lock().expect("the log's lock");
        let newest = events
            .iter()
            .rfind(|(on, of, _)| on == topic && of.as_deref() == key)
            .and_then(|(_, _, value)| value.clone());
        Box::pin(async { Ok(newest) })
    }

    fn watch(&self, _: &str, topic: &str) -> BoxStream<'static, (Option<String>, Option<Vec<u8>>)> {
        let changes = self.changes.subscribe();
        let mut newest = BTreeMap::new();
        for (on, key, value) in self.events.lock().expect("the log's lock").iter() {
            if on == topic {
                newest.insert(key.clone(), value.clone());
            }
        }
        let topic = topic.to_owned();
        let changes = futures::stream::unfold(changes, move |mut changes| {
            let topic = topic.clone();
            async move {
                loop {
                    match changes.recv().await {
                        Ok((on, key, value)) if on == topic => {
                            return Some(((key, value), changes));
                        }
                        Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => return None,
                    }
                }
            }
        });
        Box::pin(futures::stream::iter(newest).chain(changes))
    }
}

/// The native component that exports `locket:keyvalue/store`, over a [`Log`].
struct Store(Log);

impl Native for Store {
    fn name(&self) -> &str {
        "log"
    }

    fn link(&self, _: &mut Linker<State>, _: &Placement, _: &Declaration) -> wasmtime::Result<()> {
        Ok(())
    }

    fn handle(&self, _: Principal, _: Message) -> BoxFuture<'static, locket::Result<Message>> {
        Box::pin(async {
            Err(Error::Reject(
                "the log is reached through its interface".into(),
            ))
        })
    }

    fn apply(&self, _: Arc<Declaration>) {}

    fn events(&self) -> Option<Arc<dyn Events>> {
        Some(Arc::new(self.0.clone()))
    }
}

/// Returns the builder of a locket of the host `one`, with `log` on it as the native component
/// that exports `locket:keyvalue/store`.
fn logged(log: &Log) -> kernel::test::Builder {
    let world = World {
        imports: Vec::new(),
        exports: vec![KEYVALUE_STORE.into()],
    };
    let log = log.clone();
    Locket::builder()
        .host("one")
        .native(&["one"], world, move |_| Store(log.clone()))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newer_signed_declaration_published_on_its_topic_is_applied() {
    let log = Log::new();
    let locket = logged(&log).build().await;
    let mut newer = locket.declaration().clone();
    newer.serial = 2;
    let signed = Some(locket::encode(&locket.sign(&newer)));
    let set = log.set("locket", Signed::TOPIC, None, signed).await;
    assert_eq!(set, Ok(()));
    let applied = async {
        while locket.host("one").status().serial != Some(2) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    within(10, applied).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn status_is_published_when_what_the_host_runs_changes() {
    let log = Log::new();
    let locket = logged(&log).build().await;
    let serial = |serial: u64| {
        move |value: &[u8]| locket::decode::<Status>(value).is_ok_and(|s| s.serial == Some(serial))
    };
    within(10, log.published(Status::TOPIC, serial(1))).await;
    let mut newer = locket.declaration().clone();
    newer.serial = 2;
    locket.declare(&newer);
    within(10, log.published(Status::TOPIC, serial(2))).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_guest_standard_error_line_is_published_as_a_diagnostic() {
    let log = Log::new();
    let locket = logged(&log)
        .component("site", guest("site"), &["one"])
        .component("prover", guest("prover"), &["one"])
        .build()
        .await;
    within(60, locket.running()).await;
    let trapped: Result<bool, Error> = ask(&*run(&locket), "check", &(proof(b""),)).await;
    assert!(matches!(trapped, Err(Error::Retry(_))), "{trapped:?}");
    let panicked = |value: &[u8]| {
        locket::decode::<Diagnostic>(value).is_ok_and(|diagnostic| {
            diagnostic.component == "prover" && diagnostic.line.contains("a proof has a digest")
        })
    };
    within(10, log.published(Diagnostic::TOPIC, panicked)).await;
}

/// What the site's `check` answers, through `with`.
type Checked = locket::Result<Result<bool, Fail>>;

/// A native component that, once given its kernel, asks the site's `check` through `with` from a
/// task of its own until the site runs, and sends what it answers.
struct Asker(Arc<Mutex<Option<oneshot::Sender<Checked>>>>);

impl Native for Asker {
    fn name(&self) -> &str {
        "asker"
    }

    fn link(&self, _: &mut Linker<State>, _: &Placement, _: &Declaration) -> wasmtime::Result<()> {
        Ok(())
    }

    fn handle(&self, _: Principal, _: Message) -> BoxFuture<'static, locket::Result<Message>> {
        Box::pin(async { Err(Error::Reject("the asker exports nothing".into())) })
    }

    fn apply(&self, _: Arc<Declaration>) {}

    fn start(&self, kernel: Kernel) {
        let Some(answer) = self.0.lock().expect("the asker's lock").take() else {
            return;
        };
        tokio::spawn(async move {
            loop {
                let checked = kernel.with("site", |accessor, instance| {
                    Box::pin(async move {
                        let check = accessor.with(|mut store| {
                            let run = instance.get_export_index(&mut store, None, RUN);
                            let run = run.ok_or_else(|| wasmtime::format_err!("no `{RUN}`"))?;
                            let check = instance.get_export_index(&mut store, Some(&run), "check");
                            let check = check.ok_or_else(|| wasmtime::format_err!("no `check`"))?;
                            instance.get_typed_func::<(Proof,), (Result<bool, Fail>,)>(
                                &mut store, &check,
                            )
                        })?;
                        let (checked,) = check.call_concurrent(accessor, (proof(b"x"),)).await?;
                        Ok(checked)
                    })
                });
                match checked.await {
                    Err(Error::Retry(_)) => tokio::time::sleep(Duration::from_millis(50)).await,
                    checked => return drop(answer.send(checked)),
                }
            }
        });
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_native_component_given_its_kernel_calls_a_guests_export_through_with() {
    let (answer, answered) = oneshot::channel();
    let answer = Arc::new(Mutex::new(Some(answer)));
    let _locket = Locket::builder()
        .host("one")
        .component("site", guest("site"), &["one"])
        .component("prover", guest("prover"), &["one"])
        .native(&["one"], World::default(), move |_| Asker(answer.clone()))
        .build()
        .await;
    let checked = within(60, answered).await.expect("the asker answers");
    assert!(matches!(checked, Ok(Ok(true))), "{checked:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_store_host_keeps_through_a_sweep_what_its_keep_set_names_and_skips_it_with_none() {
    let locket = Locket::builder()
        .host("one")
        .stores(&["one"])
        .collect(Duration::from_millis(50))
        .build()
        .await;
    let store = locket.host("one").store().expect("the kernel runs");
    let add = |bytes: &'static [u8]| {
        let store = store.clone();
        async move {
            let added = store.blobs().add_bytes(bytes).temp_tag().await;
            added.expect("the blob is added").hash()
        }
    };
    let holds = |hash: iroh_blobs::Hash| {
        let store = store.clone();
        async move {
            let status = store.blobs().status(hash).await;
            matches!(status, Ok(BlobStatus::Complete { .. }))
        }
    };
    let (named, unnamed) = (add(b"named").await, add(b"unnamed").await);
    within(10, store.swept()).await;
    assert!(
        holds(named).await && holds(unnamed).await,
        "the sweep is skipped"
    );
    let kept = HashSet::from([locket::Hash(*named.as_bytes())]);
    store.keep(move || {
        let kept = kept.clone();
        Box::pin(async move { Ok(kept) })
    });
    within(10, store.swept()).await;
    assert!(holds(named).await, "a blob the keep-set names is kept");
    assert!(
        !holds(unnamed).await,
        "a blob the keep-set does not name is removed"
    );
}

/// Returns the lines of `file`; none where it does not read.
fn lines(file: &Path) -> usize {
    std::fs::read_to_string(file).map_or(0, |read| read.lines().count())
}

/// Waits until `file` has `count` lines.
async fn grown(file: &Path, count: usize) {
    while lines(file) < count {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_fails_is_restarted_and_one_that_returns_ok_is_not_until_it_changes() {
    let locket = Locket::builder()
        .host("one")
        .component("run", guest("run"), &["one"])
        .edit("run", |run| {
            run.grants.filesystem.insert("/data".into(), Mode::Write);
        })
        .build()
        .await;
    let data = locket.directories("one").root.join("data");
    let runs = data.join("runs");
    within(30, grown(&runs, 1)).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(lines(&runs), 1, "a run that returns ok is not restarted");
    let mut changed = locket.declaration().clone();
    for exit in ["err", "trap"] {
        std::fs::write(data.join("exit"), exit).expect("the exit is written");
        let before = lines(&runs);
        changed.serial += 1;
        let run = changed
            .components
            .get_mut("run")
            .expect("the declaration states `run`");
        run.settings
            .insert("exit".into(), Setting::Value(exit.into()));
        locket.declare(&changed);
        within(30, grown(&runs, before + 3)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_component_reads_the_locket_s_id_as_a_setting() {
    let locket = Locket::builder()
        .host("one")
        .component("settings", guest("settings"), &["one"])
        .edit("settings", |settings| {
            settings
                .grants
                .filesystem
                .insert("/data".into(), Mode::Write);
        })
        .build()
        .await;
    let written = locket
        .directories("one")
        .root
        .join("data")
        .join("locket-id");
    within(30, grown(&written, 1)).await;
    let read = std::fs::read_to_string(&written).expect("the setting is written");
    let id: identity::Id<identity::Locket> = read.parse().expect("the setting is an id");
    let name = kernel::test::NAME
        .parse()
        .expect("the locket's name is a name");
    assert_eq!(id, locket.root().child(&name).id());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_component_granted_a_loopback_port_is_refused_a_bind_of_it_on_another_address() {
    let locket = Locket::builder()
        .host("one")
        .component("bind", guest("bind"), &["one"])
        .edit("bind", |bind| {
            bind.grants.filesystem.insert("/data".into(), Mode::Write);
            bind.grants.sockets.loopback = vec![47391];
        })
        .build()
        .await;
    let written = locket.directories("one").root.join("data").join("bound");
    within(30, grown(&written, 2)).await;
    let bound = std::fs::read_to_string(&written).expect("the binds are written");
    let ended = |name: &str| {
        let line = bound.lines().find(|line| line.starts_with(name));
        line.map(|line| line[name.len()..].trim().to_owned())
    };
    assert_eq!(ended("loopback").as_deref(), Some("bound"), "{bound}");
    let any = ended("any").expect("the bind on any address is written");
    assert!(any.contains("AccessDenied"), "{bound}");
}
