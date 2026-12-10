//! `log` as the kernel's native component, on the test locket, each test named as the
//! rule it states.
//!
//! The guest is built first, by `log/guests/build`, and read from
//! `log/guests/target/wasm32-wasip3/release`: `app` reaches the log through `locket:keyvalue`,
//! watches as its grant states, and exports `log:app/app`.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kernel::test::Locket;
use runtime::Native;
use schema::Schema;
use schema::declaration::{Use, World};
use schema::log::Put;
use schema::native::Request;
use schema::{Error, Name, Topic};
use serde::{Deserialize, Serialize};

/// What the guest exports to the tests.
const APP: &str = "log:app/app";

/// The native component the tests send as.
const TEST: &str = "test";

/// The topic most tests use.
const NOTES: &str = "test:notes@1";

/// `log:app/app`'s `contention`.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
struct Contention {
    failed: bool,
    current: Option<Vec<u8>>,
    retried: bool,
}

/// `log:app/app`'s `refusal`.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
enum Refusal {
    NoSuchStore,
    AccessDenied,
    Other(String),
}

/// An event of [`NOTES`] with no key, which native code publishes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
struct Note(String);

impl schema::Event for Note {
    const TOPIC: Topic = Topic::from_static(NOTES);
    type Key = ();

    fn key(&self) {}
}

/// `log:app/app`'s `change`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
struct Change {
    key: String,
    value: Option<Vec<u8>>,
    read: Option<Vec<u8>>,
}

/// States a function of `log:app/app` as a request: its parameters, its name, and the `ok` of
/// its `result`.
macro_rules! function {
    ($request:ident ($($parameter:ty),*) = $function:literal -> $response:ty) => {
        #[doc = concat!("`log:app/app`'s `", $function, "`.")]
        #[derive(Debug, Clone, Serialize, Deserialize, Schema)]
        struct $request($($parameter),*);

        impl Request for $request {
            const INTERFACE: &'static str = APP;
            const FUNCTION: &'static str = $function;
            type Response = $response;
        }
    };
}

function!(Set(String, String, Vec<u8>) = "set" -> ());
function!(Get(String, String) = "get" -> Option<Vec<u8>>);
function!(Delete(String, String) = "delete" -> ());
function!(Contend(String, String, Vec<u8>, Vec<u8>) = "contend" -> Contention);
function!(Probe(String, String) = "probe" -> Option<Refusal>);
function!(Keys(String) = "keys" -> Vec<String>);
function!(Watched() = "watched" -> Vec<Change>);

/// A component of the guest: its name, its hosts, and the topics its grant states.
type App<'a> = (&'a str, &'a [&'a str], &'a [(&'a str, &'a [Use])]);

/// A test locket, `log` on every host, and the runtime's kernel of [`Sender`] on each host,
/// which the tests send as.
struct Test {
    locket: Locket,
    senders: Arc<Mutex<BTreeMap<String, runtime::Kernel>>>,
}

/// Returns the file of the guest.
fn guest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../log/guests/target/wasm32-wasip3/release/guest_app.wasm")
}

/// Returns a running locket of `hosts`, whose store hosts are `stores`, with `log` on every host
/// and each of `apps`.
async fn locket(hosts: &[&str], stores: &[&str], apps: &[App<'_>]) -> Test {
    let test = built(hosts, stores, apps).await;
    within(60, test.locket.running()).await;
    test
}

/// The native component the tests send as, which imports the app's export.
struct Sender;

impl Native for Sender {
    const NAME: &'static str = TEST;
}

/// Returns the locket [`locket`] returns, the moment it is built.
async fn built(hosts: &[&str], stores: &[&str], apps: &[App<'_>]) -> Test {
    let mut builder = Locket::builder().seed(7);
    for host in hosts {
        builder = builder.host(host);
    }
    let sender = World {
        imports: vec![APP.to_owned()],
        exports: Vec::new(),
    };
    let senders: Arc<Mutex<BTreeMap<String, runtime::Kernel>>> = Arc::default();
    let held = senders.clone();
    builder = builder
        .stores(stores)
        .native(hosts, sender, move |host, kernel| {
            let mut held = held.lock().expect("the senders' lock");
            held.insert(host.to_owned(), kernel);
            Sender
        });
    for &(name, placed, grants) in apps {
        let grants: BTreeMap<Topic, BTreeSet<Use>> = grants
            .iter()
            .map(|&(topic, uses)| {
                (
                    topic.parse().expect("a topic"),
                    uses.iter().copied().collect(),
                )
            })
            .collect();
        builder = builder.component(name, guest(), placed);
        builder = builder.edit(name, move |component| component.grants.topics = grants);
    }
    Test {
        locket: builder.build().await,
        senders,
    }
}

/// Asks `request` of `log:app/app` of `component` on `host`, as [`Sender`] there, and returns
/// the `ok` of its `result`.
fn ask<R: Request>(
    test: &Test,
    host: &str,
    component: &str,
    request: R,
) -> impl Future<Output = Result<R::Response, Error>> + use<R> {
    let kernel = test.senders.lock().expect("the senders' lock")[host].clone();
    let component = component.parse::<Name>().expect("a component's name");
    async move {
        let response = kernel
            .request(&Name::from_static(TEST), None, &component, request)
            .await?;
        Ok(response.value)
    }
}

/// Returns what `attempt` returns once it is `Ok`, trying again for 30 seconds.
async fn until<T, F: Future<Output = Result<T, Error>>>(mut attempt: impl FnMut() -> F) -> T {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        match attempt().await {
            Ok(value) => return value,
            Err(error) => assert!(
                tokio::time::Instant::now() < deadline,
                "still failing: {error}"
            ),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Returns what `read` returns once `holds` is true of it, reading again for 30 seconds.
async fn once<T: std::fmt::Debug, F: Future<Output = Result<T, Error>>>(
    mut read: impl FnMut() -> F,
    holds: impl Fn(&T) -> bool,
) -> T {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let read = read().await;
        match read {
            Ok(value) if holds(&value) => return value,
            read => assert!(
                tokio::time::Instant::now() < deadline,
                "never held: {read:?}"
            ),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Returns `future`'s output, within `seconds`.
async fn within<T>(seconds: u64, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(seconds), future)
        .await
        .expect("in time")
}

/// Returns `value` as bytes.
fn bytes(value: &str) -> Vec<u8> {
    value.as_bytes().to_vec()
}

/// Returns the operator's kernel of `test`'s locket, started with no component and applying its
/// declaration.
async fn operator(test: &Test) -> kernel::Kernel {
    let operator = test
        .locket
        .operator([], test.locket.directories("operator"));
    let operator = operator
        .await
        .start()
        .await
        .expect("the operator's kernel starts");
    operator
        .declare(test.locket.sign(test.locket.declaration()))
        .expect("the operator's kernel applies the declaration");
    operator
}

/// Publishes `note` on [`NOTES`] with no key, as the operator's kernel `operator`.
async fn publish(operator: &kernel::Kernel, note: &str) {
    let put = Put::publish(&Note(note.to_owned()));
    let log = operator.log();
    until(|| async { log.append(vec![put.clone()]).await.map_err(Error::from) }).await;
}

/// Hands every host `test`'s declaration with `edit` made, as the next serial.
fn redeclare(test: &Test, edit: impl FnOnce(&mut schema::declaration::Declaration)) {
    let mut declaration = test.locket.declaration().clone();
    declaration.serial += 1;
    edit(&mut declaration);
    test.locket.declare(&declaration);
}

const READ_PRODUCE: &[Use] = &[Use::Read, Use::Produce];

#[tokio::test(flavor = "multi_thread")]
async fn a_component_s_first_set_sent_the_moment_the_locket_is_built_and_redeclared_is_acknowledged()
 {
    let apps: &[App<'_>] = &[("app", &["a", "b"], &[(NOTES, READ_PRODUCE)])];
    let test = built(&["a", "b"], &["a"], apps).await;
    redeclare(&test, |_| ());
    within(60, test.locket.running()).await;
    let on_a = ask(
        &test,
        "a",
        "app",
        Set(Into::into(NOTES), Into::into("a"), Into::into(bytes("v"))),
    );
    let on_b = ask(
        &test,
        "b",
        "app",
        Set(Into::into(NOTES), Into::into("b"), Into::into(bytes("v"))),
    );
    assert_eq!(on_a.await, Ok(()));
    assert_eq!(on_b.await, Ok(()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_component_on_a_host_that_is_no_store_host_sets_a_key_and_reads_it_back() {
    let test = locket(
        &["a", "b"],
        &["a"],
        &[("app", &["b"], &[(NOTES, READ_PRODUCE)])],
    )
    .await;
    until(|| {
        ask(
            &test,
            "b",
            "app",
            Set(Into::into(NOTES), Into::into("k"), Into::into(bytes("v"))),
        )
    })
    .await;
    let read: Option<Vec<u8>> =
        until(|| ask(&test, "b", "app", Get(Into::into(NOTES), Into::into("k")))).await;
    assert_eq!(read, Some(bytes("v")));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_swap_fails_with_cas_failed_once_another_component_has_set_the_key() {
    let test = locket(&["a"], &["a"], &[("app", &["a"], &[(NOTES, READ_PRODUCE)])]).await;
    until(|| {
        ask(
            &test,
            "a",
            "app",
            Set(
                Into::into(NOTES),
                Into::into("k"),
                Into::into(bytes("first")),
            ),
        )
    })
    .await;
    let params = Contend(NOTES.into(), "k".into(), bytes("changed"), bytes("swapped"));
    let contention: Contention = until(|| ask(&test, "a", "app", params.clone())).await;
    let expected = Contention {
        failed: true,
        current: Some(bytes("changed")),
        retried: true,
    };
    assert_eq!(contention, expected);
    let read: Option<Vec<u8>> =
        until(|| ask(&test, "a", "app", Get(Into::into(NOTES), Into::into("k")))).await;
    assert_eq!(read, Some(bytes("swapped")));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_topic_outside_the_grant_is_access_denied_for_each_use() {
    const READ: &str = "test:read@1";
    const WRITE: &str = "test:write@1";
    const NONE: &str = "test:none@1";
    let grants: &[(&str, &[Use])] = &[(READ, &[Use::Read]), (WRITE, &[Use::Produce])];
    let test = locket(&["a"], &["a"], &[("app", &["a"], grants)]).await;
    // The log answers before any refusal is asked of it.
    until(|| {
        ask(
            &test,
            "a",
            "app",
            Set(Into::into(WRITE), Into::into("k"), Into::into(bytes("v"))),
        )
    })
    .await;
    until(|| ask(&test, "a", "app", Get(Into::into(READ), Into::into("k")))).await;
    let probe = |how: &'static str, topic: &'static str| {
        ask(&test, "a", "app", Probe(Into::into(how), Into::into(topic)))
    };
    let uses = [
        "get",
        "exists",
        "keys",
        "set",
        "delete",
        "increment",
        "swap",
    ];
    for how in uses {
        let refused = probe(how, NONE).await;
        assert_eq!(
            refused,
            Ok(Some(Refusal::AccessDenied)),
            "{how} of an ungranted topic"
        );
    }
    for how in ["set", "delete", "increment", "swap"] {
        let refused = probe(how, READ).await;
        assert_eq!(
            refused,
            Ok(Some(Refusal::AccessDenied)),
            "{how} of a read topic"
        );
    }
    for how in ["get", "exists", "keys"] {
        let refused = probe(how, WRITE).await;
        assert_eq!(
            refused,
            Ok(Some(Refusal::AccessDenied)),
            "{how} of a produced topic"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_watcher_is_told_the_topic_as_it_stands_when_it_starts_then_each_change_and_a_removal() {
    let apps: &[App<'_>] = &[
        ("writer", &["a"], &[(NOTES, READ_PRODUCE)]),
        ("board", &[], &[(NOTES, &[Use::Read, Use::Watch])]),
    ];
    let test = locket(&["a"], &["a"], apps).await;
    for (key, value) in [("x", "1"), ("y", "1"), ("x", "2")] {
        until(|| {
            ask(
                &test,
                "a",
                "writer",
                Set(Into::into(NOTES), Into::into(key), Into::into(bytes(value))),
            )
        })
        .await;
    }
    // The board starts once the topic holds events.
    redeclare(&test, |declaration| {
        let board = declaration.components.get_mut("board").expect("the board");
        board.hosts = vec![Name::from_static("a")];
    });
    let watched = || ask(&test, "a", "board", Watched());
    let told = |key: &str, value: Option<&str>| Change {
        key: key.into(),
        value: value.map(bytes),
        read: value.map(bytes),
    };
    let standing = once(watched, |watched| watched.len() >= 2).await;
    assert_eq!(standing, [told("y", Some("1")), told("x", Some("2"))]);
    until(|| {
        ask(
            &test,
            "a",
            "writer",
            Set(Into::into(NOTES), Into::into("z"), Into::into(bytes("3"))),
        )
    })
    .await;
    until(|| {
        ask(
            &test,
            "a",
            "writer",
            Delete(Into::into(NOTES), Into::into("y")),
        )
    })
    .await;
    let changed = once(watched, |watched| watched.len() >= 4).await;
    assert_eq!(changed[2..], [told("z", Some("3")), told("y", None)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_watcher_that_was_down_is_told_only_each_key_s_newest_event() {
    let apps: &[App<'_>] = &[
        ("writer", &["a"], &[(NOTES, READ_PRODUCE)]),
        (
            "board",
            &["a"],
            &[(NOTES, &[Use::Read, Use::Produce, Use::Watch])],
        ),
    ];
    let test = locket(&["a"], &["a"], apps).await;
    // The board traps when it is told `t`, and is down while `x` changes.
    until(|| {
        ask(
            &test,
            "a",
            "writer",
            Set(
                Into::into(NOTES),
                Into::into("t"),
                Into::into(bytes("trap")),
            ),
        )
    })
    .await;
    for value in ["1", "2", "3"] {
        until(|| {
            ask(
                &test,
                "a",
                "writer",
                Set(Into::into(NOTES), Into::into("x"), Into::into(bytes(value))),
            )
        })
        .await;
    }
    let watched = once(
        || ask(&test, "a", "board", Watched()),
        |watched| watched.iter().any(|told| told.key == "x"),
    )
    .await;
    let x: Vec<_> = watched.iter().filter(|told| told.key == "x").collect();
    assert_eq!(x.len(), 1, "{watched:?}");
    assert_eq!(x[0].value, Some(bytes("3")));
}

#[tokio::test(flavor = "multi_thread")]
async fn with_the_store_host_cut_off_a_request_is_answered_an_error_and_delivery_resumes_when_it_heals()
 {
    let grants: &[(&str, &[Use])] = &[(NOTES, &[Use::Read, Use::Produce, Use::Watch])];
    let test = locket(&["a", "b"], &["a"], &[("app", &["b"], grants)]).await;
    let set = |key: &'static str, value: &'static str| {
        ask(
            &test,
            "b",
            "app",
            Set(Into::into(NOTES), Into::into(key), Into::into(bytes(value))),
        )
    };
    until(|| set("k", "one")).await;
    let watched = || ask(&test, "b", "app", Watched());
    let told = |value: &'static str| {
        move |watched: &Vec<Change>| watched.iter().any(|told| told.value == Some(bytes(value)))
    };
    once(watched, told("one")).await;
    let (a, b) = (test.locket.host("a").id(), test.locket.host("b").id());
    test.locket.network().partition(a, b);
    let read = within(
        30,
        ask(&test, "b", "app", Get(Into::into(NOTES), Into::into("k"))),
    )
    .await;
    assert!(read.is_err(), "{read:?}");
    test.locket.network().heal(a, b);
    until(|| set("k", "two")).await;
    once(watched, told("two")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_component_reads_the_newest_event_of_a_topic_with_no_key_as_the_empty_key() {
    let test = locket(&["a"], &["a"], &[("app", &["a"], &[(NOTES, READ_PRODUCE)])]).await;
    let operator = operator(&test).await;
    for note in ["one", "two"] {
        publish(&operator, note).await;
    }
    until(|| {
        ask(
            &test,
            "a",
            "app",
            Set(
                Into::into(NOTES),
                Into::into("k"),
                Into::into(bytes("keyed")),
            ),
        )
    })
    .await;
    let read: Option<Vec<u8>> =
        until(|| ask(&test, "a", "app", Get(Into::into(NOTES), Into::into("")))).await;
    assert_eq!(read, Some(schema::encode(&Note("two".into()))));
    let keys: Vec<String> = until(|| ask(&test, "a", "app", Keys(Into::into(NOTES)))).await;
    assert_eq!(keys, ["", "k"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_watcher_is_told_an_event_with_no_key_as_a_value_set_at_the_empty_key() {
    let apps: &[App<'_>] = &[("board", &["a"], &[(NOTES, &[Use::Read, Use::Watch])])];
    let test = locket(&["a"], &["a"], apps).await;
    publish(&operator(&test).await, "one").await;
    let watched = once(
        || ask(&test, "a", "board", Watched()),
        |watched| !watched.is_empty(),
    )
    .await;
    let one = schema::encode(&Note("one".into()));
    let told = Change {
        key: String::new(),
        value: Some(one.clone()),
        read: Some(one),
    };
    assert_eq!(watched, [told]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_value_the_operator_appends_is_read_by_a_component_and_the_reverse() {
    let test = locket(&["a"], &["a"], &[("app", &["a"], &[(NOTES, READ_PRODUCE)])]).await;
    let operator = operator(&test).await;
    let log = operator.log().clone();
    let notes = NOTES.parse::<Topic>().expect("a topic");
    let put = Put {
        topic: notes.clone(),
        key: "k1".into(),
        value: Some(bytes("v1")),
        when: None,
    };
    until(|| async { log.append(vec![put.clone()]).await.map_err(Error::from) }).await;
    let read: Option<Vec<u8>> =
        until(|| ask(&test, "a", "app", Get(NOTES.into(), "k1".into()))).await;
    assert_eq!(read, Some(bytes("v1")));
    until(|| {
        ask(
            &test,
            "a",
            "app",
            Set(NOTES.into(), "k2".into(), bytes("v2")),
        )
    })
    .await;
    let read = once(
        || async { log.get(&notes, "k2").await.map_err(Error::from) },
        Option::is_some,
    )
    .await;
    let author = read.as_ref().map(|event| event.author.to_string());
    assert_eq!(author.as_deref(), Some("component:app@a"));
    assert_eq!(read.and_then(|event| event.value), Some(bytes("v2")));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_component_of_the_operator_s_kernel_reaches_nothing_outside_its_grants() {
    const READ: &str = "test:read@1";
    const NONE: &str = "test:none@1";
    let grants: &[(&str, &[Use])] = &[(READ, &[Use::Read])];
    let test = locket(&["a"], &["a"], &[("app", &["a"], grants)]).await;
    let mut app = test.locket.declaration().components["app"].clone();
    app.hosts = Vec::new();
    let app_name = Name::from_static("app");
    let operator = test.locket.operator(
        [(app_name.clone(), app)],
        test.locket.directories("operator"),
    );
    let operator = operator
        .await
        .start()
        .await
        .expect("the operator's kernel starts");
    operator
        .declare(test.locket.sign(test.locket.declaration()))
        .expect("the operator's kernel applies the declaration");
    let probe = |how: &str, topic: &str| {
        let probe = Probe(how.into(), topic.into());
        let (operator, app_name) = (operator.clone(), app_name.clone());
        async move {
            let answer = operator.request(None, &app_name, probe).await;
            answer.map(|answer| answer.value)
        }
    };
    until(|| probe("get", READ)).await;
    for (how, topic) in [("get", NONE), ("set", NONE), ("set", READ)] {
        let refused = until(|| probe(how, topic)).await;
        assert_eq!(refused, Some(Refusal::AccessDenied), "{how} of {topic}");
    }
}
