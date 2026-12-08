//! `log` as the kernel's native component, on the kernel's test locket, each test named as the
//! rule it states.
//!
//! The guest is built first, by `log/guests/build`, and read from
//! `log/guests/target/wasm32-wasip3/release`: `app` reaches the log through `locket:keyvalue` and
//! `locket:messaging`, watches and consumes as its grant states, and exports `log:app/app`.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kernel::test::Locket;
use kernel::{Function, Native};
use locket::declaration::{Use, World};
use locket::log::Position;
use locket::{Error, Name, Topic};
use log::native::Component;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// What the guest exports to the tests.
const APP: &str = "log:app/app";

/// The native component the tests send as.
const TEST: &str = "test";

/// The topic most tests use.
const NOTES: &str = "test:notes@1";

/// `log:app/app`'s `contention`.
#[derive(Debug, PartialEq, Eq, Deserialize)]
struct Contention {
    failed: bool,
    current: Option<Vec<u8>>,
    retried: bool,
}

/// `log:app/app`'s `refusal`.
#[derive(Debug, PartialEq, Eq, Deserialize)]
enum Refusal {
    NoSuchStore,
    AccessDenied,
    PermissionDenied,
    Other(String),
}

/// `log:app/app`'s `delivery`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Delivery {
    topic: String,
    data: Vec<u8>,
    attempt: u32,
    metadata: Vec<(String, String)>,
}

/// `log:app/app`'s `change`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Change {
    key: String,
    value: Option<Vec<u8>>,
    read: Option<Vec<u8>>,
}

/// A component of the guest: its name, its hosts, and the topics its grant states.
type App<'a> = (&'a str, &'a [&'a str], &'a [(&'a str, &'a [Use])]);

/// A test locket with `log` on every host, and each host's `log`.
struct Test {
    locket: Locket,
    logs: BTreeMap<String, Component>,
    _directory: tempfile::TempDir,
}

/// Returns the file of the guest.
fn guest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("guests/target/wasm32-wasip3/release/guest_app.wasm")
}

/// Returns the milliseconds since the Unix epoch.
fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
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
    let directory = tempfile::tempdir().expect("a directory");
    let logs: Arc<Mutex<BTreeMap<String, Component>>> = Arc::default();
    let mut builder = Locket::builder().seed(7);
    for host in hosts {
        builder = builder.host(host);
    }
    let (made, root) = (logs.clone(), directory.path().to_owned());
    let sender = World {
        imports: vec![APP.to_owned()],
        exports: Vec::new(),
    };
    builder = builder
        .stores(stores)
        .handler(hosts, locket::native::log(), move |host, kernel| {
            let log = Component::new(kernel, root.join(host), now);
            let mut made = made.lock().expect("the logs' lock");
            made.insert(host.to_owned(), log.clone());
            log
        })
        .native(hosts, sender, |_, _| Sender);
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
    let locket = builder.build().await;
    let logs = std::mem::take(&mut *logs.lock().expect("the logs' lock"));
    Test {
        locket,
        logs,
        _directory: directory,
    }
}

/// Asks `function` of `log:app/app` of `component` on `host` with `params`, and returns its
/// result, a `result<R, error>`.
fn ask<P: Serialize + Send + 'static, R: DeserializeOwned + Send + 'static>(
    test: &Test,
    host: &str,
    component: &str,
    function: &str,
    params: P,
) -> impl Future<Output = Result<R, Error>> + use<P, R> {
    let kernel = test.locket.host(host).clone();
    let (host, component, function) = (
        host.parse::<Name>().expect("a host's name"),
        component.to_owned(),
        function.to_owned(),
    );
    async move {
        let function = Function {
            component: &component,
            interface: APP,
            name: &function,
        };
        let response = kernel
            .call::<P, Result<R, Error>>(TEST, function, Some(&host), params)
            .await?;
        response.value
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

/// Hands every host `test`'s declaration with `edit` made, as the next serial.
fn redeclare(test: &Test, edit: impl FnOnce(&mut locket::declaration::Declaration)) {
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
    let on_a = ask::<_, ()>(&test, "a", "app", "set", (NOTES, "a", bytes("v")));
    let on_b = ask::<_, ()>(&test, "b", "app", "set", (NOTES, "b", bytes("v")));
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
    until(|| ask::<_, ()>(&test, "b", "app", "set", (NOTES, "k", bytes("v")))).await;
    let read: Option<Vec<u8>> = until(|| ask(&test, "b", "app", "get", (NOTES, "k"))).await;
    assert_eq!(read, Some(bytes("v")));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_swap_fails_with_cas_failed_once_another_component_has_set_the_key() {
    let test = locket(&["a"], &["a"], &[("app", &["a"], &[(NOTES, READ_PRODUCE)])]).await;
    until(|| ask::<_, ()>(&test, "a", "app", "set", (NOTES, "k", bytes("first")))).await;
    let params = (NOTES, "k", bytes("changed"), bytes("swapped"));
    let contention: Contention = until(|| ask(&test, "a", "app", "contend", params.clone())).await;
    let expected = Contention {
        failed: true,
        current: Some(bytes("changed")),
        retried: true,
    };
    assert_eq!(contention, expected);
    let read: Option<Vec<u8>> = until(|| ask(&test, "a", "app", "get", (NOTES, "k"))).await;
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
    until(|| ask::<_, ()>(&test, "a", "app", "set", (WRITE, "k", bytes("v")))).await;
    until(|| ask::<_, Option<Vec<u8>>>(&test, "a", "app", "get", (READ, "k"))).await;
    let probe = |how: &'static str, topic: &'static str| {
        ask::<_, Option<Refusal>>(&test, "a", "app", "probe", (how, topic))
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
    for topic in [NONE, READ] {
        let refused = probe("publish", topic).await;
        assert_eq!(
            refused,
            Ok(Some(Refusal::PermissionDenied)),
            "publish to {topic}"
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
        until(|| ask::<_, ()>(&test, "a", "writer", "set", (NOTES, key, bytes(value)))).await;
    }
    // The board starts once the topic holds events.
    redeclare(&test, |declaration| {
        let board = declaration.components.get_mut("board").expect("the board");
        board.hosts = vec![Name::from_static("a")];
    });
    let watched = || ask::<_, Vec<Change>>(&test, "a", "board", "watched", ());
    let told = |key: &str, value: Option<&str>| Change {
        key: key.into(),
        value: value.map(bytes),
        read: value.map(bytes),
    };
    let standing = once(watched, |watched| watched.len() >= 2).await;
    assert_eq!(standing, [told("y", Some("1")), told("x", Some("2"))]);
    until(|| ask::<_, ()>(&test, "a", "writer", "set", (NOTES, "z", bytes("3")))).await;
    until(|| ask::<_, ()>(&test, "a", "writer", "delete", (NOTES, "y"))).await;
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
    until(|| ask::<_, ()>(&test, "a", "writer", "set", (NOTES, "t", bytes("trap")))).await;
    for value in ["1", "2", "3"] {
        until(|| ask::<_, ()>(&test, "a", "writer", "set", (NOTES, "x", bytes(value)))).await;
    }
    let watched = once(
        || ask::<_, Vec<Change>>(&test, "a", "board", "watched", ()),
        |watched| watched.iter().any(|told| told.key == "x"),
    )
    .await;
    let x: Vec<_> = watched.iter().filter(|told| told.key == "x").collect();
    assert_eq!(x.len(), 1, "{watched:?}");
    assert_eq!(x[0].value, Some(bytes("3")));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_consumer_is_handed_each_event_once_in_order_and_one_that_keeps_failing_is_passed_over() {
    const DEAD: &str = "locket:dead-letter@1";
    let grants: &[(&str, &[Use])] = &[(NOTES, &[Use::Produce, Use::Consume]), (DEAD, &[Use::Read])];
    let test = locket(&["a"], &["a"], &[("app", &["a"], grants)]).await;
    for data in ["one", "fail-two", "poison", "three"] {
        until(|| ask::<_, ()>(&test, "a", "app", "publish", (NOTES, bytes(data)))).await;
    }
    let handled = once(
        || ask::<_, Vec<Delivery>>(&test, "a", "app", "handled", ()),
        |handled| handled.len() >= 3,
    )
    .await;
    let order: Vec<_> = handled
        .iter()
        .map(|handled| (handled.data.clone(), handled.attempt))
        .collect();
    assert_eq!(
        order,
        [
            (bytes("one"), 1),
            (bytes("fail-two"), 2),
            (bytes("three"), 1)
        ]
    );
    let metadata: BTreeMap<_, _> = handled[0].metadata.iter().cloned().collect();
    assert_eq!(metadata.get("author").map(String::as_str), Some("app"));
    assert_eq!(metadata.get("host").map(String::as_str), Some("a"));
    assert!(metadata.contains_key("offset") && metadata.contains_key("time"));
    assert!(handled.iter().all(|handled| handled.topic == NOTES));
    let dead = once(
        || ask::<_, Vec<String>>(&test, "a", "app", "keys", (DEAD,)),
        |keys| !keys.is_empty(),
    )
    .await;
    assert_eq!(dead.len(), 1, "{dead:?}");
    assert!(dead[0].starts_with(&format!("app {NOTES} ")), "{dead:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_consumer_restarted_is_handed_events_from_its_position() {
    const POSITION: &str = "locket:position@1";
    let grants: &[(&str, &[Use])] = &[
        (NOTES, &[Use::Produce, Use::Consume]),
        (POSITION, &[Use::Read]),
    ];
    let test = locket(&["a", "b"], &["a"], &[("app", &["a", "b"], grants)]).await;
    for data in ["one", "two"] {
        until(|| ask::<_, ()>(&test, "a", "app", "publish", (NOTES, bytes(data)))).await;
    }
    let handled = once(
        || ask::<_, Vec<Delivery>>(&test, "a", "app", "handled", ()),
        |handled| handled.len() == 2,
    )
    .await;
    let offset = handled[1]
        .metadata
        .iter()
        .find(|(name, _)| name == "offset");
    let offset: u64 = offset
        .and_then(|(_, offset)| offset.parse().ok())
        .expect("an offset");
    // The position is appended once the handler answers.
    once(
        || ask::<_, Option<Vec<u8>>>(&test, "a", "app", "get", (POSITION, "app test:notes@1")),
        |position| {
            let position = position.as_deref().map(locket::decode::<Position>);
            position.is_some_and(|position| position.is_ok_and(|held| held.offset == offset))
        },
    )
    .await;
    // The consumer runs on the first host its declaration lists: it moves to `b`.
    redeclare(&test, |declaration| {
        let app = declaration.components.get_mut("app").expect("the app");
        app.hosts = vec![Name::from_static("b"), Name::from_static("a")];
    });
    until(|| ask::<_, ()>(&test, "b", "app", "publish", (NOTES, bytes("three")))).await;
    let handled = once(
        || ask::<_, Vec<Delivery>>(&test, "b", "app", "handled", ()),
        |handled| !handled.is_empty(),
    )
    .await;
    let data: Vec<_> = handled.iter().map(|handled| handled.data.clone()).collect();
    assert_eq!(data, [bytes("three")]);
}

#[tokio::test(flavor = "multi_thread")]
async fn with_the_store_host_cut_off_a_request_is_answered_an_error_and_delivery_resumes_when_it_heals()
 {
    let grants: &[(&str, &[Use])] = &[(NOTES, &[Use::Read, Use::Produce, Use::Consume])];
    let test = locket(&["a", "b"], &["a"], &[("app", &["b"], grants)]).await;
    until(|| ask::<_, ()>(&test, "b", "app", "publish", (NOTES, bytes("one")))).await;
    let handled = || ask::<_, Vec<Delivery>>(&test, "b", "app", "handled", ());
    once(handled, |handled| handled.len() == 1).await;
    let (a, b) = (test.locket.host("a").id(), test.locket.host("b").id());
    test.locket.network().partition(a, b);
    let read = within(
        30,
        ask::<_, Option<Vec<u8>>>(&test, "b", "app", "get", (NOTES, "k")),
    )
    .await;
    assert!(read.is_err(), "{read:?}");
    test.locket.network().heal(a, b);
    until(|| ask::<_, ()>(&test, "b", "app", "publish", (NOTES, bytes("two")))).await;
    // Delivery is at least once: `one` may be handed again, its position not yet appended.
    let two = |handled: &Vec<Delivery>| handled.iter().any(|handled| handled.data == bytes("two"));
    once(handled, two).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_component_reads_the_newest_event_of_a_topic_with_no_key_as_the_empty_key() {
    let test = locket(&["a"], &["a"], &[("app", &["a"], &[(NOTES, READ_PRODUCE)])]).await;
    for data in ["one", "two"] {
        until(|| ask::<_, ()>(&test, "a", "app", "publish", (NOTES, bytes(data)))).await;
    }
    until(|| ask::<_, ()>(&test, "a", "app", "set", (NOTES, "k", bytes("keyed")))).await;
    let read: Option<Vec<u8>> = until(|| ask(&test, "a", "app", "get", (NOTES, ""))).await;
    assert_eq!(read, Some(bytes("two")));
    let keys: Vec<String> = until(|| ask(&test, "a", "app", "keys", (NOTES,))).await;
    assert_eq!(keys, ["", "k"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_watcher_is_told_an_event_with_no_key_as_a_value_set_at_the_empty_key() {
    let apps: &[App<'_>] = &[
        ("writer", &["a"], &[(NOTES, READ_PRODUCE)]),
        ("board", &["a"], &[(NOTES, &[Use::Read, Use::Watch])]),
    ];
    let test = locket(&["a"], &["a"], apps).await;
    until(|| ask::<_, ()>(&test, "a", "writer", "publish", (NOTES, bytes("one")))).await;
    let watched = once(
        || ask::<_, Vec<Change>>(&test, "a", "board", "watched", ()),
        |watched| !watched.is_empty(),
    )
    .await;
    let told = Change {
        key: String::new(),
        value: Some(bytes("one")),
        read: Some(bytes("one")),
    };
    assert_eq!(watched, [told]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_value_set_through_kernel_events_is_read_by_a_component_and_the_reverse() {
    let test = locket(&["a"], &["a"], &[("app", &["a"], &[(NOTES, READ_PRODUCE)])]).await;
    let events = test.logs["a"].events().expect("`log` has events");
    let notes = NOTES.parse::<Topic>().expect("a topic");
    until(|| events.set("app", &notes, "k1", Some(bytes("v1")))).await;
    let read: Option<Vec<u8>> = until(|| ask(&test, "a", "app", "get", (NOTES, "k1"))).await;
    assert_eq!(read, Some(bytes("v1")));
    until(|| ask::<_, ()>(&test, "a", "app", "set", (NOTES, "k2", bytes("v2")))).await;
    let read = once(|| events.get("app", &notes, "k2"), Option::is_some).await;
    assert_eq!(read, Some(bytes("v2")));
}
