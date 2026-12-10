//! The kernel on the test locket, each test named as the rule it states.
//!
//! The components are built first, by `kernel/guests/build`, and read from
//! `kernel/guests/target/wasm32-wasip3/release`: `site` imports `verify:prover/prover`, which
//! `prover` exports, and `web` exports `wasi:http/handler`. The tests send as the principal
//! [`TEST`], a native component declared with no code.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::stream::BoxStream;
use http_body_util::{BodyExt as _, Empty};
use kernel::test::{App, Locket, Output};
use kernel::{Kernel, Message};
use log::{Offset, Put};
use schema::Schema;
use schema::declaration::{Mode, Setting, Signed, Source, World};
use schema::interface::HTTP_HANDLER;
use schema::kernel::{Declare, Diagnostic, State as Running, Status};
use schema::native::{KERNEL, Request, SSH};
use schema::ssh::Open;
use schema::{Error, Event as _, Name, TopicName};
use serde::{Deserialize, Serialize};

/// The interface the site imports and the prover exports.
const PROVER: &str = "verify:prover/prover@1.0.0";

/// What the site exports to the tests.
const RUN: &str = "link:site/run";

/// The principal the tests send as.
const TEST: &str = "test";

/// The bytes each guest's memory grows to at most.
const MEMORY: u64 = 4 << 20;

/// The bytes that flow each way in the streaming tests.
const FIVE_MIB: u64 = 5 << 20;

/// A size no test reaches before it cuts the connection.
const ENDLESS: u64 = 1 << 50;

/// The bytes that flow before a test cuts the connection.
const BEFORE_CUT: u64 = 1 << 20;

/// `verify:prover/prover`'s `workload`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
struct Workload {
    name: String,
    steps: u32,
    tags: Vec<String>,
    seed: Option<u64>,
}

/// `verify:prover/prover`'s `proof`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
struct Proof {
    digest: Vec<u8>,
    took: u64,
}

/// `link:site/run`'s `tally`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
struct Tally {
    proof: Proof,
    sent: u64,
    received: u64,
    intact: bool,
    ended: Result<(), Error>,
}

/// `link:site/run`'s `check`: whether a proof is one.
#[derive(Debug, Serialize, Deserialize, Schema)]
struct Check(Proof);

impl Request for Check {
    const INTERFACE: &'static str = RUN;
    const FUNCTION: &'static str = "check";
    type Response = bool;
}

/// `link:site/run`'s `prove`: a workload proved by the prover, over a transcript of a size.
#[derive(Debug, Serialize, Deserialize, Schema)]
struct Prove(Workload, u64);

impl Request for Prove {
    const INTERFACE: &'static str = RUN;
    const FUNCTION: &'static str = "prove";
    type Response = Tally;
}

/// `link:site/run`'s `count`: the bytes of the stream the request carries.
#[derive(Debug, Serialize, Deserialize, Schema)]
struct Count(());

impl Request for Count {
    const INTERFACE: &'static str = RUN;
    const FUNCTION: &'static str = "count";
    type Response = u64;
}

/// `verify:prover/prover`'s `check`.
#[derive(Debug, Serialize, Deserialize, Schema)]
struct ProverCheck(Proof);

impl Request for ProverCheck {
    const INTERFACE: &'static str = PROVER;
    const FUNCTION: &'static str = "check";
    type Response = bool;
}

/// Returns the file of the guest `name`.
fn guest(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../kernel/guests/target/wasm32-wasip3/release")
        .join(format!("guest_{name}.wasm"))
}

/// Returns the world that imports `imports` and exports nothing.
fn importing(imports: &[&str]) -> World {
    World {
        imports: imports.iter().map(|&import| import.to_owned()).collect(),
        exports: Vec::new(),
    }
}

/// Returns a locket of `hosts`, with the site on `site` and the prover on `prover` where it is
/// named, each bounded to [`MEMORY`], and [`TEST`] on every host; joined by iroh where `iroh`.
async fn built(hosts: &[&str], site: &str, prover: Option<&str>, iroh: bool) -> Locket {
    let mut builder = Locket::builder().seed(3);
    for host in hosts {
        builder = builder.host(host);
    }
    if iroh {
        builder = builder.iroh();
    }
    builder = builder.principal(TEST, hosts, importing(&[RUN]));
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

/// Returns the kernel of the host `one`, where the site runs.
fn run(locket: &Locket) -> Kernel {
    locket.host("one")
}

/// Asks the site `request`, from [`TEST`] on `kernel`'s host.
async fn ask<R: Request>(
    kernel: &Kernel,
    request: impl Into<Message<R>>,
) -> Result<R::Response, Error> {
    let (test, site) = (Name::from_static(TEST), Name::from_static("site"));
    let response = kernel.request(&test, None, &site, request).await;
    response.map(|response| response.value)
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
async fn requests_are_answered(run: &Kernel) {
    let checked: Result<bool, Error> = ask(run, Check(proof(b"x"))).await;
    assert_eq!(checked, Ok(true));
    let workload = workload(&["a", "bc"]);
    let tally: Tally = within(10, ask(run, Prove(workload.clone(), 1024u64)))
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
async fn streams_flow(run: &Kernel) {
    let tally: Tally = within(60, ask(run, Prove(workload(&[]), FIVE_MIB)))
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
async fn ends_are_carried(run: &Kernel) {
    let clean: Tally = within(10, ask(run, Prove(workload(&[]), 1024u64)))
        .await
        .expect("the prover proves");
    assert_eq!((clean.received, clean.ended), (1024, Ok(())));
    let rejected: Tally = within(10, ask(run, Prove(workload(&["reject-input"]), 1024u64)))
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
    requests_are_answered(&run(&locket)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn streams_of_5_mib_flow_both_ways_at_once_each_guest_bounded_to_4_mib() {
    let locket = built(&["one"], "one", Some("one"), false).await;
    streams_flow(&run(&locket)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_and_streams_are_linked_across_two_kernels() {
    let locket = built(&["one", "two"], "one", Some("two"), false).await;
    requests_are_answered(&run(&locket)).await;
    streams_flow(&run(&locket)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_and_streams_are_linked_across_two_kernels_on_iroh() {
    let locket = built(&["one", "two"], "one", Some("two"), true).await;
    requests_are_answered(&run(&locket)).await;
    streams_flow(&run(&locket)).await;
    ends_are_carried(&run(&locket)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_that_ends_clean_resolves_its_future_ok_in_the_receiving_guest() {
    ends_are_carried(&run(&built(&["one"], "one", Some("one"), false).await)).await;
    ends_are_carried(&run(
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
            ask(&run(&locket), Prove(workload(&["reject"]), 1024u64)),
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
    let site = run(&locket).clone();
    let stalled =
        tokio::spawn(async move { ask(&site, Prove(workload(&["stall"]), ENDLESS)).await });
    within(10, locket.network().carried(BEFORE_CUT, 0)).await;
    locket.network().partition(one, two);
    let stalled = within(10, stalled).await.expect("the request ends");
    assert!(matches!(stalled, Err(Error::Retry(_))), "{stalled:?}");

    // Cut after the answer, once the site has read the transcript: each stream ends short, and
    // the transcript's future resolves `err(retry(..))` in the site.
    let locket = built(&["one", "two"], "one", Some("two"), false).await;
    let (one, two) = (locket.host("one").id(), locket.host("two").id());
    let site = run(&locket).clone();
    let proving = tokio::spawn(async move { ask(&site, Prove(workload(&[]), ENDLESS)).await });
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
            value: Count(()),
            streams: vec![Box::pin(futures::stream::iter(chunks))],
        };
        let counted = within(10, ask::<Count>(&run(&locket), request)).await;
        assert_eq!(counted, Ok(3000));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trapped_instance_is_restarted_and_its_requests_in_flight_are_answered_retry() {
    let locket = built(&["one"], "one", Some("one"), false).await;
    let site = run(&locket);
    let trapped: Result<bool, Error> = ask(&site, Check(proof(b""))).await;
    assert!(matches!(trapped, Err(Error::Retry(_))), "{trapped:?}");
    let restarted = async {
        loop {
            match ask(&site, Check(proof(b"x"))).await {
                Ok(checked) => return checked,
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    };
    assert!(within(10, restarted).await);
}

/// Returns the status and the body of the response to a `GET` of `http://app.test/` that
/// [`TEST`] on `locket`'s host `one` sends through its imported `wasi:http/handler`.
async fn fetched(locket: &Locket) -> (http::StatusCode, Bytes) {
    let body = Empty::<Bytes>::new()
        .map_err(|never| match never {})
        .boxed_unsync();
    let request = http::Request::get("http://app.test/served").body(body);
    let request = request.expect("the request is whole");
    let test = Name::from_static(TEST);
    let response = within(10, locket.http_from("one", &test, request)).await;
    let status = response.status();
    let body = response.into_body().collect().await;
    (status, body.expect("the body is read").to_bytes())
}

/// Asks the app `app` on `locket`'s host `one` to check a proof, from [`TEST`].
async fn checked(locket: &Locket) -> Result<bool, Error> {
    let (test, app) = (Name::from_static(TEST), Name::from_static("app"));
    let checked = locket
        .host("one")
        .request(&test, None, &app, ProverCheck(proof(b"x")))
        .await;
    checked.map(|checked| checked.value)
}

/// Waits until `locket`'s host `one` shows `component` in a state `holds` is true of.
async fn shown(locket: &Locket, component: &str, holds: impl Fn(&Running) -> bool) {
    while !locket
        .host("one")
        .status()
        .components
        .get(component)
        .is_some_and(&holds)
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_restated_serves_from_its_old_instance_until_its_new_file_is_held_and_runs() {
    let locket = Locket::builder()
        .host("one")
        .principal(TEST, &["one"], importing(&[PROVER, HTTP_HANDLER]))
        .app("app", guest("prover"), &["one"])
        .edit("app", |app| app.hostnames = vec!["app.test".into()])
        .build()
        .await;
    within(60, locket.running()).await;
    assert_eq!(checked(&locket).await, Ok(true));

    let web = App::read("app", guest("web")).await;
    let mut restated = locket.declaration().clone();
    restated.serial = 2;
    let component = restated
        .components
        .get_mut("app")
        .expect("`app` is declared");
    component.source = Source::Store(web.built());
    component.world = web.world.clone();
    component.world.exports.push(PROVER.into());
    locket.declare(&restated);
    within(
        30,
        shown(&locket, "app", |state| {
            matches!(state, Running::Replacing(_))
        }),
    )
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let status = locket.host("one").status();
    assert!(
        matches!(status.components["app"], Running::Replacing(_)),
        "its new file is absent: {status:?}"
    );
    assert_eq!(checked(&locket).await, Ok(true), "the old instance checks");
    let (status, _) = fetched(&locket).await;
    assert_eq!(
        status,
        http::StatusCode::NOT_FOUND,
        "the old instance has no handler"
    );

    locket.place("one", &web);
    within(
        30,
        shown(&locket, "app", |state| *state == Running::Running),
    )
    .await;
    let (status, body) = fetched(&locket).await;
    assert_eq!((status, &body[..]), (http::StatusCode::OK, &b"/served"[..]));
    let checked = checked(&locket).await;
    assert!(matches!(checked, Err(Error::Reject(_))), "{checked:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_component_reaches_nothing_its_world_does_not_import() {
    let locket = Locket::builder()
        .host("one")
        .principal(TEST, &["one"], importing(&[RUN]))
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
    let checked = ask(&run(&locket), Check(proof(b"x"))).await;
    assert!(matches!(checked, Err(Error::Retry(_))), "{checked:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_from_a_host_the_declaration_does_not_place_the_sender_on_is_refused() {
    let locket = built(&["one", "two", "three"], "one", Some("two"), false).await;
    let (two, site, prover) = (
        Name::from_static("two"),
        Name::from_static("site"),
        Name::from_static("prover"),
    );
    for (host, admitted) in [("one", true), ("three", false)] {
        let checked = locket
            .host(host)
            .request(&site, Some(&two), &prover, ProverCheck(proof(b"x")))
            .await;
        if admitted {
            assert!(checked.is_ok(), "{checked:?}");
        } else {
            assert!(matches!(checked, Err(Error::Reject(_))), "{checked:?}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_for_a_name_reaches_the_component_that_serves_it_on_another_host() {
    let edge = World {
        imports: vec![HTTP_HANDLER.into()],
        exports: Vec::new(),
    };
    let locket = Locket::builder()
        .host("one")
        .host("two")
        .principal("edge", &["one"], edge)
        .component("web", guest("web"), &["two"])
        .edit("web", |web| web.hostnames = vec!["web.test".into()])
        .build()
        .await;
    within(60, locket.running()).await;
    let body = Empty::<Bytes>::new()
        .map_err(|never| match never {})
        .boxed_unsync();
    let request = http::Request::get("http://web.test/notes?page=2").body(body);
    let request = request.expect("the request is whole");
    let response = within(10, locket.http("one", request)).await;
    let status = response.status();
    let body = response
        .into_body()
        .collect()
        .await
        .expect("the body is read")
        .to_bytes();
    assert_eq!(
        (status, String::from_utf8_lossy(&body).into_owned()),
        (http::StatusCode::OK, "/notes?page=2".to_owned())
    );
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
    let kernel = Name::from_static(KERNEL);
    let declared = locket
        .host("one")
        .request(
            &kernel,
            Some(&Name::from_static("two")),
            &kernel,
            Declare(locket.sign(&newer)),
        )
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
    let declare = Declare(locket.sign(locket.declaration()));
    let kernel = Name::from_static(KERNEL);
    let declared = locket
        .host("one")
        .request(&kernel, Some(&Name::from_static("two")), &kernel, declare)
        .await;
    assert!(declared.is_ok(), "{declared:?}");
    assert_eq!(two.status().serial, Some(1));
}

/// Returns the builder of a locket of the host `one`, its store host, with [`TEST`] on it.
fn logged() -> kernel::test::Builder {
    Locket::builder()
        .host("one")
        .stores(&["one"])
        .principal(TEST, &["one"], importing(&[RUN]))
}

/// Returns the running operator's kernel of `locket`, which runs `components`.
async fn operator(
    locket: &Locket,
    components: impl IntoIterator<Item = (Name, schema::declaration::Component)>,
) -> Kernel {
    let directories = locket.directories("operator");
    let builder = locket.operator(components, directories).await;
    builder.start().await.expect("the operator's kernel starts")
}

/// Waits until an event of `topic`, as `one`'s kernel reads it, holds a value as `holds` states.
async fn published(locket: &Locket, topic: &TopicName, holds: impl Fn(&[u8]) -> bool) {
    let log = locket.host("one").log().clone();
    loop {
        let events = log.range(topic, Offset::from(0), 4096).await;
        let mut values = events
            .iter()
            .flatten()
            .filter_map(|event| event.value.as_deref());
        if values.any(&holds) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newer_signed_declaration_published_on_its_topic_is_applied() {
    let locket = logged().build().await;
    let operator = operator(&locket, []).await;
    operator
        .declare(locket.sign(locket.declaration()))
        .expect("the operator's kernel applies the declaration");
    let mut newer = locket.declaration().clone();
    newer.serial = 2;
    let put = || Put {
        topic: Signed::TOPIC,
        key: String::new(),
        value: Some(schema::encode(&locket.sign(&newer))),
        when: None,
    };
    let published = async {
        while operator.log().append(vec![put()]).await.is_err() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    within(30, published).await;
    let applied = async {
        while locket.host("one").status().serial != Some(2) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    within(10, applied).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn status_is_published_when_what_the_host_runs_changes() {
    let locket = logged().build().await;
    let serial = |serial: u64| {
        move |value: &[u8]| schema::decode::<Status>(value).is_ok_and(|s| s.serial == Some(serial))
    };
    within(30, published(&locket, &Status::TOPIC, serial(1))).await;
    let mut newer = locket.declaration().clone();
    newer.serial = 2;
    locket.declare(&newer);
    within(30, published(&locket, &Status::TOPIC, serial(2))).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_rebooted_with_the_store_host_publishes_once_its_components_run_again_a_status_that_shows_them_running()
 {
    let locket = Locket::builder()
        .host("one")
        .host("two")
        .stores(&["one"])
        .component("site", guest("site"), &["two"])
        .component("prover", guest("prover"), &["two"])
        .build()
        .await;
    within(60, locket.running()).await;
    let hosts = locket.hosts();
    tokio::join!(hosts.reboot("one", &[]), hosts.reboot("two", &[]));
    within(60, locket.running()).await;
    let shown = async {
        loop {
            let mut shown = true;
            for host in ["one", "two"] {
                let running = locket.host(host).status();
                let statuses = locket.host("one").log().topic::<Status>();
                let logged = statuses.get(&Name::from_static(host)).await;
                let logged = logged.ok().flatten().and_then(|event| event.value);
                let ran = running
                    .components
                    .values()
                    .all(|state| *state == Running::Running);
                shown &= ran && logged.as_ref() == Some(&running);
            }
            if shown {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    within(30, shown).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_guest_standard_error_line_is_published_as_a_diagnostic() {
    let locket = logged()
        .component("site", guest("site"), &["one"])
        .component("prover", guest("prover"), &["one"])
        .build()
        .await;
    within(60, locket.running()).await;
    let trapped: Result<bool, Error> = ask(&run(&locket), Check(proof(b""))).await;
    assert!(matches!(trapped, Err(Error::Retry(_))), "{trapped:?}");
    let panicked = |value: &[u8]| {
        schema::decode::<Diagnostic>(value).is_ok_and(|diagnostic| {
            diagnostic.component == "prover" && diagnostic.line.contains("a proof has a digest")
        })
    };
    within(30, published(&locket, &Diagnostic::TOPIC, panicked)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_principal_s_request_reaches_a_guest_s_export_once_the_guest_runs() {
    let locket = Locket::builder()
        .host("one")
        .component("site", guest("site"), &["one"])
        .component("prover", guest("prover"), &["one"])
        .principal("asker", &["one"], importing(&[RUN]))
        .build()
        .await;
    let (asker, site) = (Name::from_static("asker"), Name::from_static("site"));
    let asked = async {
        loop {
            let checked = locket
                .host("one")
                .request(&asker, None, &site, Check(proof(b"x")))
                .await
                .map(|checked| checked.value);
            match checked {
                Err(Error::Retry(_)) => tokio::time::sleep(Duration::from_millis(50)).await,
                checked => return checked,
            }
        }
    };
    let checked = within(60, asked).await;
    assert!(matches!(checked, Ok(true)), "{checked:?}");
}

/// Returns the site as a component of an operator's kernel: its world, `link:site/run` exported
/// and the prover's interface imported, as `locket` built it.
fn site_of(locket: &Locket) -> schema::declaration::Component {
    let mut site = locket.declaration().components["site"].clone();
    site.hosts = Vec::new();
    site
}

#[tokio::test(flavor = "multi_thread")]
async fn an_operator_s_kernel_runs_its_components_with_no_declaration() {
    let locket = built(&["one"], "one", Some("one"), false).await;
    let prover = locket.declaration().components["prover"].clone();
    let components = [
        (Name::from_static("site"), site_of(&locket)),
        (Name::from_static("prover"), prover),
    ];
    let operator = operator(&locket, components).await;
    assert_eq!(operator.declaration(), None);
    let (kernel, site) = (Name::from_static(KERNEL), Name::from_static("site"));
    let checked = async {
        loop {
            match operator
                .request(&kernel, None, &site, Check(proof(b"x")))
                .await
            {
                Ok(checked) => return checked.value,
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    };
    assert!(within(60, checked).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_of_the_operator_s_is_admitted_by_a_host_and_stamped_operator_in_the_log() {
    let locket = logged()
        .component("prover", guest("prover"), &["one"])
        .build()
        .await;
    within(60, locket.running()).await;
    let operator = operator(&locket, []).await;
    let (one, prover) = (Name::from_static("one"), Name::from_static("prover"));
    let kernel = Name::from_static(KERNEL);
    let checked = operator
        .request(&kernel, Some(&one), &prover, ProverCheck(proof(b"x")))
        .await;
    assert_eq!(checked.map(|checked| checked.value), Ok(true));
    operator
        .declare(locket.sign(locket.declaration()))
        .expect("the operator's kernel applies the declaration");
    let topic: TopicName = "test:notes@1".parse().expect("a topic");
    let put = Put {
        topic: topic.clone(),
        key: "k".into(),
        value: Some(b"v".to_vec()),
        when: None,
    };
    let appended = async {
        while operator.log().append(vec![put.clone()]).await.is_err() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    within(30, appended).await;
    let event = operator
        .log()
        .get(&topic, "k")
        .await
        .expect("the log answers");
    let event = event.expect("the event is appended");
    assert_eq!(event.author, schema::Principal::Operator);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_component_of_the_operator_s_kernel_reaches_nothing_its_world_does_not_import() {
    let locket = built(&["one"], "one", Some("one"), false).await;
    let mut site = site_of(&locket);
    site.world.imports.retain(|import| import != PROVER);
    let operator = operator(&locket, [(Name::from_static("site"), site)]).await;
    let refused = async {
        loop {
            let status = operator.status();
            if matches!(status.components.get("site"), Some(Running::Restarting(_))) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    within(30, refused).await;
    let (kernel, site) = (Name::from_static(KERNEL), Name::from_static("site"));
    let checked = operator
        .request(&kernel, None, &site, Check(proof(b"x")))
        .await;
    assert!(matches!(checked, Err(Error::Retry(_))), "{checked:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_whose_key_is_the_locket_s_is_the_operator_and_is_admitted() {
    let locket = Locket::builder()
        .host("one")
        .program(
            &ssh::sshd().display().to_string(),
            |_, stdout: Vec<u8>| async move {
                Output {
                    stdout,
                    ..Output::default()
                }
            },
        )
        .build()
        .await;
    within(60, locket.running()).await;
    let open = || {
        let input: BoxStream<'static, schema::Result<Bytes>> = Box::pin(futures::stream::empty());
        Message {
            value: Open,
            streams: vec![input],
        }
    };
    let (kernel, one, ssh) = (
        Name::from_static(KERNEL),
        Name::from_static("one"),
        Name::from_static(SSH),
    );
    let operator = operator(&locket, []).await;
    let admitted = operator
        .request::<Open>(&kernel, Some(&one), &ssh, open())
        .await;
    assert!(admitted.is_ok(), "{:?}", admitted.err());

    locket.join("stranger").await;
    let stranger = locket.host("stranger");
    stranger
        .declare(locket.sign(locket.declaration()))
        .expect("the stranger applies the declaration");
    let refused = stranger
        .request::<Open>(&kernel, Some(&one), &ssh, open())
        .await;
    assert!(
        matches!(refused, Err(Error::Reject(_))),
        "{:?}",
        refused.err()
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
