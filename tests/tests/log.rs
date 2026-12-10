//! The log's rules: through `locket:keyvalue` as a component reaches it, and as a store host's
//! own log is used, over the store hosts of one locket.
//!
//! The guest is built first, by `log/guests/build`: `app` reaches the log through
//! `locket:keyvalue`, watches as its grants state, and exports `log:app/app`.

use std::assert_matches;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt as _;
use locket_test::{QUIET, Sim};
use log::{Error, Item, Log, Offset, Put, Record, When};
use schema::declaration::Declaration;
use schema::native::Request;
use schema::test::{CLOUD, GUEST, LAPTOP};
use schema::{Name, Placement, Principal, Retention, Schema, TopicName};
use serde::{Deserialize, Serialize};

/// What the guest exports to the tests.
const APP: &str = "log:app/app";

/// The topic most tests use.
const NOTES: TopicName = TopicName::from_static("test:notes@1");
const MARKS: TopicName = TopicName::from_static("test:marks@1");
const RUNS: TopicName = TopicName::from_static("test:runs@1");
const STATES: TopicName = TopicName::from_static("test:states@1");
const LINES: TopicName = TopicName::from_static("test:lines@1");

/// The canonical hosts, `cloud` the one store host, and the apps `tail`.
macro_rules! canonical {
    ($apps:literal) => {
        concat!(
            r#"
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
"#,
            $apps
        )
    };
}

/// The canonical locket with `app` on `laptop` and `guest`.
const ONE_APP: &str = canonical!(
    r#"
[apps.app]
source = "github:example/app"
hosts = ["laptop", "guest"]
hostnames = []
"#
);

/// The canonical locket with `writer` on `laptop` and `board` on `guest`.
const WRITER_AND_BOARD: &str = canonical!(
    r#"
[apps.writer]
source = "github:example/writer"
hosts = ["laptop"]
hostnames = []

[apps.board]
source = "github:example/board"
hosts = ["guest"]
hostnames = []
"#
);

/// The canonical hosts, each of them a store host.
const STORES: &str = r#"
[locket]
name = "test"

[hosts.laptop]
platform = "aarch64-darwin"
roles = ["builder", "log"]
modules = ["base"]
users = []

[hosts.guest]
platform = "aarch64-linux"
roles = ["builder", "log"]
modules = ["base"]
users = []

[hosts.cloud]
platform = "aarch64-linux"
roles = ["log", "object", "edge"]
modules = ["base"]
users = []

[apps.tester]
source = "github:example/tester"
hosts = ["laptop", "guest", "cloud"]
hostnames = []
"#;

/// The canonical locket, with `tester` on each host.
const ONE_STORE: &str = canonical!(
    r#"
[apps.tester]
source = "github:example/tester"
hosts = ["laptop", "guest", "cloud"]
hostnames = []
"#
);

/// The `tester`'s `component.toml`: it reads and produces each topic the log's rules use.
const TESTER: &str = r#"
memory = "64 MiB"

[grants]
topics = { "test:notes@1" = ["read", "produce"], "test:marks@1" = ["read", "produce"], "test:runs@1" = ["read", "produce"], "test:states@1" = ["read", "produce"], "test:lines@1" = ["read", "produce"] }

[topics."test:notes@1"]
retention = "forever"

[topics."test:marks@1"]
retention = "forever"

[topics."test:runs@1"]
retention = "forever"

[topics."test:states@1"]
retention = "forever"

[topics."test:lines@1"]
retention = "forever"
"#;

/// An `app`'s `component.toml`: it reads and produces the topic `test:notes@1`.
const READS_AND_PRODUCES: &str = r#"
memory = "64 MiB"

[grants]
topics = { "test:notes@1" = ["read", "produce"] }

[topics."test:notes@1"]
retention = "forever"
"#;

/// An `app`'s `component.toml`: it reads, produces and watches `test:notes@1`.
const WATCHES: &str = r#"
memory = "64 MiB"

[grants]
topics = { "test:notes@1" = ["read", "produce", "watch"] }

[topics."test:notes@1"]
retention = "forever"
"#;

/// A `board`'s `component.toml`: it reads, produces and watches the topic another declares.
const BOARD: &str = r#"
memory = "64 MiB"

[grants]
topics = { "test:notes@1" = ["read", "produce", "watch"] }
"#;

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

/// An event of `test:notes@1` with no key, which native code publishes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
struct Note(String);

impl schema::Event for Note {
    const TOPIC: TopicName = NOTES;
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

/// Returns the directory of a guest app's source: the guest's world and its dependencies, and
/// `component` as its `component.toml`, under `directory`.
fn source(directory: &Path, name: &str, component: &str) -> PathBuf {
    let guests = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../log/guests");
    let source = directory.join(name);
    std::fs::create_dir_all(&source).expect("a directory");
    std::fs::copy(guests.join("app/wit/world.wit"), source.join("world.wit")).expect("the world");
    std::os::unix::fs::symlink(guests.join("wit"), source.join("deps")).expect("the deps");
    std::fs::write(source.join("component.toml"), component).expect("component.toml");
    source
}

/// Returns the file of the built guest.
fn wasm() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../log/guests/target/wasm32-wasip3/release/guest_app.wasm")
}

/// Returns the log of the kernel of `host`, as the component `component` placed on it reaches it.
fn store(sim: &Sim, host: &Name, component: &str) -> Log {
    let author = Placement {
        component: app(component),
        host: host.clone(),
    };
    sim.kernel(host).log().by(Principal::Component(author))
}

/// Starts the locket `locket` with the app `tester` on each host, which the tests append as.
async fn started(locket: &str) -> (Sim, tempfile::TempDir) {
    let apps = tempfile::tempdir().expect("a directory");
    let tester = source(apps.path(), "tester", TESTER);
    let sim = Sim::builder(locket)
        .release(&[])
        .app("github:example/tester", tester, wasm())
        .start()
        .await;
    (sim, apps)
}

/// Returns the `app` of `name`.
fn app(name: &str) -> Name {
    name.parse().expect("a component's name")
}

/// Asks `request` of `log:app/app` of the component `to` on `host`, as the operator.
async fn ask<R: Request>(
    sim: &Sim,
    host: &Name,
    to: &str,
    request: R,
) -> Result<R::Response, schema::Error> {
    let answered = sim.request(&app(to), Some(host), request).await;
    answered.map(|answered| answered.value)
}

/// Returns what `request` is answered once it is answered.
async fn tell<R: Request + Clone>(sim: &Sim, host: &Name, to: &str, request: R) -> R::Response {
    sim.until(async || ask(sim, host, to, request.clone()).await.ok())
        .await
}

/// Returns `value` as bytes.
fn bytes(value: &str) -> Vec<u8> {
    value.as_bytes().to_vec()
}

/// Returns a put of `value` at `key` of `topic`, on condition `when`.
fn put(topic: &TopicName, key: &str, value: &str, when: Option<When>) -> Put {
    Put {
        topic: topic.clone(),
        key: key.to_owned(),
        value: Some(bytes(value)),
        when,
    }
}

/// Appends `puts` through `log` once a store leads, and returns how the append ended.
async fn append(sim: &Sim, log: &Log, puts: Vec<Put>) -> Result<Range<Offset>, Error> {
    sim.until(async || match log.append(puts.clone()).await {
        Err(error) if error.is_transient() => None,
        ended => Some(ended),
    })
    .await
}

/// Appends one put through `log`, and returns its offset.
async fn push(sim: &Sim, log: &Log, put: Put) -> u64 {
    let appended = append(sim, log, vec![put]).await.expect("appended");
    u64::from(appended.start)
}

/// Returns every event of `topic` through `log` once a store leads.
async fn events(sim: &Sim, log: &Log, topic: &TopicName) -> Vec<Record> {
    sim.until(async || {
        let mut items = Box::pin(log.subscribe(topic, Offset::default()));
        let mut records = Vec::new();
        while let Some(item) = items.next().await {
            match item {
                Ok(Item::Record(record)) => records.push(record),
                Ok(Item::Live) => return Some(records),
                Err(error) if error.is_transient() => return None,
                Err(error) => panic!("the topic is not read: {error:?}"),
            }
        }
        None
    })
    .await
}

/// Returns the offsets of the events of `topic` through `log`.
async fn offsets(sim: &Sim, log: &Log, topic: &TopicName) -> Vec<u64> {
    let events = events(sim, log, topic).await;
    events.iter().map(|event| u64::from(event.offset)).collect()
}

#[tokio::test(start_paused = true)]
async fn a_component_s_first_set_sent_once_the_locket_is_redeclared_is_acknowledged() {
    let apps = tempfile::tempdir().expect("a directory");
    let sim = Sim::builder(ONE_APP)
        .release(&[])
        .app(
            "github:example/app",
            source(apps.path(), "app", READS_AND_PRODUCES),
            wasm(),
        )
        .start()
        .await;
    sim.declare(|_| ()).await;
    sim.settled().await;
    let set = async |host: &Name, key: &str| {
        let set = Set(NOTES.to_string(), key.to_owned(), bytes("v"));
        ask(&sim, host, "app", set).await
    };
    assert_eq!(set(&LAPTOP, "a").await, Ok(()));
    assert_eq!(set(&GUEST, "b").await, Ok(()));
}

#[tokio::test(start_paused = true)]
async fn a_component_on_a_host_that_is_no_store_host_sets_a_key_and_reads_it_back() {
    let apps = tempfile::tempdir().expect("a directory");
    let sim = Sim::builder(ONE_APP)
        .release(&[])
        .app(
            "github:example/app",
            source(apps.path(), "app", READS_AND_PRODUCES),
            wasm(),
        )
        .start()
        .await;
    tell(
        &sim,
        &GUEST,
        "app",
        Set(NOTES.to_string(), "k".into(), bytes("v")),
    )
    .await;
    let read = tell(&sim, &GUEST, "app", Get(NOTES.to_string(), "k".into())).await;
    assert_eq!(read, Some(bytes("v")));
}

#[tokio::test(start_paused = true)]
async fn a_swap_fails_with_cas_failed_once_another_component_has_set_the_key() {
    let apps = tempfile::tempdir().expect("a directory");
    let sim = Sim::builder(ONE_APP)
        .release(&[])
        .app(
            "github:example/app",
            source(apps.path(), "app", READS_AND_PRODUCES),
            wasm(),
        )
        .start()
        .await;
    tell(
        &sim,
        &GUEST,
        "app",
        Set(NOTES.to_string(), "k".into(), bytes("first")),
    )
    .await;
    let contend = Contend(
        NOTES.to_string(),
        "k".into(),
        bytes("changed"),
        bytes("swapped"),
    );
    let contention = tell(&sim, &GUEST, "app", contend).await;
    let expected = Contention {
        failed: true,
        current: Some(bytes("changed")),
        retried: true,
    };
    assert_eq!(contention, expected);
    let read = tell(&sim, &GUEST, "app", Get(NOTES.to_string(), "k".into())).await;
    assert_eq!(read, Some(bytes("swapped")));
}

#[tokio::test(start_paused = true)]
async fn a_topic_outside_the_grant_is_access_denied_for_each_use() {
    const READ: &str = "test:read@1";
    const WRITE: &str = "test:write@1";
    const NONE: &str = "test:none@1";
    let component = r#"
memory = "64 MiB"

[grants]
topics = { "test:read@1" = ["read"], "test:write@1" = ["produce"] }

[topics."test:read@1"]
retention = "forever"

[topics."test:write@1"]
retention = "forever"
"#;
    let apps = tempfile::tempdir().expect("a directory");
    let sim = Sim::builder(ONE_APP)
        .release(&[])
        .app(
            "github:example/app",
            source(apps.path(), "app", component),
            wasm(),
        )
        .start()
        .await;
    let probe = async |how: &str, topic: &str| {
        tell(&sim, &GUEST, "app", Probe(how.to_owned(), topic.to_owned())).await
    };
    let denied = Some(Refusal::AccessDenied);
    for how in [
        "get",
        "exists",
        "keys",
        "set",
        "delete",
        "increment",
        "swap",
    ] {
        assert_eq!(
            probe(how, NONE).await,
            denied,
            "{how} of an ungranted topic"
        );
    }
    for how in ["set", "delete", "increment", "swap"] {
        assert_eq!(probe(how, READ).await, denied, "{how} of a read topic");
    }
    for how in ["get", "exists", "keys"] {
        assert_eq!(probe(how, WRITE).await, denied, "{how} of a produced topic");
    }
}

#[tokio::test(start_paused = true)]
async fn a_watcher_is_told_the_topic_as_it_stands_when_it_starts_then_each_change_and_a_removal() {
    let apps = tempfile::tempdir().expect("a directory");
    let sim = Sim::builder(WRITER_AND_BOARD)
        .release(&[])
        .app(
            "github:example/writer",
            source(apps.path(), "writer", READS_AND_PRODUCES),
            wasm(),
        )
        .app(
            "github:example/board",
            source(apps.path(), "board", BOARD),
            wasm(),
        )
        .start()
        .await;
    sim.settled().await;
    sim.stop(&GUEST).await;
    for (key, value) in [("x", "1"), ("y", "1"), ("x", "2")] {
        tell(
            &sim,
            &LAPTOP,
            "writer",
            Set(NOTES.to_string(), key.into(), bytes(value)),
        )
        .await;
    }
    sim.start(&GUEST).await;
    let told = |key: &str, value: Option<&str>| Change {
        key: key.into(),
        value: value.map(bytes),
        read: value.map(bytes),
    };
    let watched = async |count: usize| {
        sim.until(async || {
            let watched = ask(&sim, &GUEST, "board", Watched()).await.ok()?;
            (watched.len() >= count).then_some(watched)
        })
        .await
    };
    assert_eq!(
        watched(2).await,
        [told("y", Some("1")), told("x", Some("2"))]
    );
    tell(
        &sim,
        &LAPTOP,
        "writer",
        Set(NOTES.to_string(), "z".into(), bytes("3")),
    )
    .await;
    tell(
        &sim,
        &LAPTOP,
        "writer",
        Delete(NOTES.to_string(), "y".into()),
    )
    .await;
    let changed = watched(4).await;
    assert_eq!(changed[2..], [told("z", Some("3")), told("y", None)]);
}

#[tokio::test(start_paused = true)]
async fn a_watcher_that_was_down_is_told_only_each_key_s_newest_event() {
    let apps = tempfile::tempdir().expect("a directory");
    let sim = Sim::builder(WRITER_AND_BOARD)
        .release(&[])
        .app(
            "github:example/writer",
            source(apps.path(), "writer", READS_AND_PRODUCES),
            wasm(),
        )
        .app(
            "github:example/board",
            source(apps.path(), "board", BOARD),
            wasm(),
        )
        .start()
        .await;
    sim.settled().await;
    // The board traps when it is told `t`, and is down while `x` changes.
    tell(
        &sim,
        &LAPTOP,
        "writer",
        Set(NOTES.to_string(), "t".into(), bytes("trap")),
    )
    .await;
    for value in ["1", "2", "3"] {
        tell(
            &sim,
            &LAPTOP,
            "writer",
            Set(NOTES.to_string(), "x".into(), bytes(value)),
        )
        .await;
    }
    let watched = sim
        .until(async || {
            let watched = ask(&sim, &GUEST, "board", Watched()).await.ok()?;
            watched
                .iter()
                .any(|told| told.key == "x")
                .then_some(watched)
        })
        .await;
    let x: Vec<_> = watched.iter().filter(|told| told.key == "x").collect();
    assert_eq!(x.len(), 1, "{watched:?}");
    assert_eq!(x[0].value, Some(bytes("3")));
}

#[tokio::test(start_paused = true)]
async fn with_the_store_host_cut_off_a_request_is_answered_an_error_and_delivery_resumes_when_it_heals()
 {
    let apps = tempfile::tempdir().expect("a directory");
    let sim = Sim::builder(ONE_APP)
        .release(&[])
        .app(
            "github:example/app",
            source(apps.path(), "app", WATCHES),
            wasm(),
        )
        .start()
        .await;
    let set = |value: &str| Set(NOTES.to_string(), "k".into(), bytes(value));
    let told = async |value: &str| {
        sim.until(async || {
            let watched = ask(&sim, &GUEST, "app", Watched()).await.ok()?;
            watched
                .iter()
                .any(|told| told.value == Some(bytes(value)))
                .then_some(())
        })
        .await;
    };
    tell(&sim, &GUEST, "app", set("one")).await;
    told("one").await;
    sim.partition(&CLOUD, &GUEST);
    let read = ask(&sim, &GUEST, "app", Get(NOTES.to_string(), "k".into())).await;
    assert_matches!(read, Err(_));
    sim.heal(&CLOUD, &GUEST);
    tell(&sim, &GUEST, "app", set("two")).await;
    told("two").await;
}

#[tokio::test(start_paused = true)]
async fn a_component_reads_the_newest_event_of_a_topic_with_no_key_as_the_empty_key() {
    let apps = tempfile::tempdir().expect("a directory");
    let sim = Sim::builder(ONE_APP)
        .release(&[])
        .app(
            "github:example/app",
            source(apps.path(), "app", READS_AND_PRODUCES),
            wasm(),
        )
        .start()
        .await;
    let log = store(&sim, &GUEST, "app");
    for note in ["one", "two"] {
        append(&sim, &log, vec![Put::publish(&Note(note.into()))])
            .await
            .expect("appended");
    }
    tell(
        &sim,
        &GUEST,
        "app",
        Set(NOTES.to_string(), "k".into(), bytes("keyed")),
    )
    .await;
    let read = tell(&sim, &GUEST, "app", Get(NOTES.to_string(), String::new())).await;
    assert_eq!(read, Some(schema::encode(&Note("two".into()))));
    let keys = tell(&sim, &GUEST, "app", Keys(NOTES.to_string())).await;
    assert_eq!(keys, ["", "k"]);
}

#[tokio::test(start_paused = true)]
async fn a_watcher_is_told_an_event_with_no_key_as_a_value_set_at_the_empty_key() {
    let apps = tempfile::tempdir().expect("a directory");
    let sim = Sim::builder(ONE_APP)
        .release(&[])
        .app(
            "github:example/app",
            source(apps.path(), "app", WATCHES),
            wasm(),
        )
        .start()
        .await;
    let log = store(&sim, &GUEST, "app");
    append(&sim, &log, vec![Put::publish(&Note("one".into()))])
        .await
        .expect("appended");
    let watched = sim
        .until(async || {
            let watched = ask(&sim, &GUEST, "app", Watched()).await.ok()?;
            (!watched.is_empty()).then_some(watched)
        })
        .await;
    let one = schema::encode(&Note("one".into()));
    let told = Change {
        key: String::new(),
        value: Some(one.clone()),
        read: Some(one),
    };
    assert_eq!(watched, [told]);
}

#[tokio::test(start_paused = true)]
async fn a_value_the_operator_appends_is_read_by_a_component_and_the_reverse() {
    let apps = tempfile::tempdir().expect("a directory");
    let sim = Sim::builder(ONE_APP)
        .release(&[])
        .app(
            "github:example/app",
            source(apps.path(), "app", READS_AND_PRODUCES),
            wasm(),
        )
        .start()
        .await;
    let log = store(&sim, &GUEST, "app");
    push(&sim, &log, put(&NOTES, "k1", "v1", None)).await;
    let read = tell(&sim, &GUEST, "app", Get(NOTES.to_string(), "k1".into())).await;
    assert_eq!(read, Some(bytes("v1")));
    tell(
        &sim,
        &GUEST,
        "app",
        Set(NOTES.to_string(), "k2".into(), bytes("v2")),
    )
    .await;
    let event = sim
        .until(async || log.get(&NOTES, "k2").await.ok().flatten())
        .await;
    let author = Principal::Component(Placement {
        component: app("app"),
        host: GUEST,
    });
    assert_eq!(event.author, author);
    assert_eq!(event.value, Some(bytes("v2")));
}

#[tokio::test(start_paused = true)]
async fn an_append_sent_to_each_store_host_is_acknowledged_whether_it_leads_or_not() {
    let (sim, _apps) = started(STORES).await;
    let stores = [CLOUD, GUEST, LAPTOP];
    for host in &stores {
        let appended = append(
            &sim,
            &store(&sim, host, "tester"),
            vec![put(&NOTES, "k", "1", None)],
        )
        .await;
        assert_matches!(appended, Ok(_), "through `{host}`");
    }
    let log = store(&sim, &CLOUD, "tester");
    assert_eq!(events(&sim, &log, &NOTES).await.len(), stores.len());
}

#[tokio::test(start_paused = true)]
async fn events_of_every_topic_share_one_order_and_a_batch_is_stored_whole() {
    let (sim, _apps) = started(STORES).await;
    let log = store(&sim, &CLOUD, "tester");
    let first = append(&sim, &log, vec![put(&NOTES, "n", "1", None)])
        .await
        .expect("appended");
    let batch = vec![
        put(&MARKS, "m", "1", None),
        put(&NOTES, "n", "2", None),
        put(&MARKS, "m", "2", None),
    ];
    let second = append(&sim, &log, batch).await.expect("appended");
    assert!(second.start >= first.end);
    assert_eq!(u64::from(second.end) - u64::from(second.start), 3);
    let (start, batch) = (u64::from(first.start), u64::from(second.start));
    assert_eq!(offsets(&sim, &log, &NOTES).await, [start, batch + 1]);
    assert_eq!(offsets(&sim, &log, &MARKS).await, [batch, batch + 2]);
    let stale = vec![
        put(&MARKS, "m", "3", None),
        put(&NOTES, "n", "3", Some(When::Absent)),
    ];
    let refused = log.append(stale).await;
    assert_matches!(refused, Err(Error::Conflict { index: 1, .. }));
    assert_eq!(offsets(&sim, &log, &MARKS).await, [batch, batch + 2]);
}

#[tokio::test(start_paused = true)]
async fn an_append_conditional_on_absent_or_at_holds_only_while_the_key_s_newest_event_is_that() {
    let (sim, _apps) = started(STORES).await;
    let log = store(&sim, &CLOUD, "tester");
    let claimed = push(&sim, &log, put(&RUNS, "job", "a", Some(When::Absent))).await;
    let again = log
        .append(vec![put(&RUNS, "job", "b", Some(When::Absent))])
        .await;
    let newest = Some(Offset::from(claimed));
    assert_matches!(again, Err(Error::Conflict { index: 0, newest: found }) if found == newest);
    let at = |offset: u64| Some(When::At(Offset::from(offset)));
    let moved = push(&sim, &log, put(&RUNS, "job", "c", at(claimed))).await;
    let stale = log.append(vec![put(&RUNS, "job", "d", at(claimed))]).await;
    assert_matches!(stale, Err(Error::Conflict { index: 0, .. }));
    let removal = Put {
        value: None,
        ..put(&RUNS, "job", "", at(moved))
    };
    push(&sim, &log, removal).await;
    push(&sim, &log, put(&RUNS, "job", "e", Some(When::Absent))).await;
    let newest = sim
        .until(async || log.get(&RUNS, "job").await.ok().flatten())
        .await;
    assert_eq!(newest.value, Some(bytes("e")));
}

#[tokio::test(start_paused = true)]
async fn an_acknowledged_event_survives_the_leader_s_loss_and_a_new_leader_is_chosen_without_help()
{
    let (sim, _apps) = started(STORES).await;
    let stores = [CLOUD, GUEST, LAPTOP];
    let mut acknowledged = Vec::new();
    // Each store is lost in turn, so the store that leads is lost at least once.
    for (position, host) in stores.iter().enumerate() {
        let survivor = store(&sim, &stores[(position + 1) % stores.len()], "tester");
        acknowledged.push(push(&sim, &survivor, put(&NOTES, host.as_str(), "before", None)).await);
        sim.stop(host).await;
        acknowledged.push(push(&sim, &survivor, put(&NOTES, host.as_str(), "after", None)).await);
        let held = offsets(&sim, &survivor, &NOTES).await;
        assert!(
            acknowledged.iter().all(|offset| held.contains(offset)),
            "{held:?}"
        );
        sim.start(host).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_store_cut_off_answers_a_transient_error_and_holds_every_event_once_healed() {
    let (sim, _apps) = started(STORES).await;
    let (cut, others) = (store(&sim, &CLOUD, "tester"), store(&sim, &GUEST, "tester"));
    let mut acknowledged = vec![push(&sim, &others, put(&NOTES, "k", "1", None)).await];
    sim.partition(&CLOUD, &GUEST);
    sim.partition(&CLOUD, &LAPTOP);
    let answer = cut.append(vec![put(&NOTES, "k", "2", None)]).await;
    assert_matches!(answer, Err(ref error) if error.is_transient());
    let read = Box::pin(cut.subscribe(&NOTES, Offset::default()))
        .next()
        .await;
    assert_matches!(read, Some(Err(ref error)) if error.is_transient());
    for value in ["3", "4"] {
        acknowledged.push(push(&sim, &others, put(&NOTES, "k", value, None)).await);
    }
    sim.heal(&CLOUD, &GUEST);
    sim.heal(&CLOUD, &LAPTOP);
    sim.until(async || {
        let held = offsets(&sim, &cut, &NOTES).await;
        acknowledged
            .iter()
            .all(|offset| held.contains(offset))
            .then_some(())
    })
    .await;
}

#[tokio::test(start_paused = true)]
#[ignore = "the leader reconciles its stores once, so a store that opens after it never joins"]
async fn a_log_of_one_store_grows_to_three_by_the_declaration_and_each_holds_every_event() {
    let (sim, _apps) = started(ONE_STORE).await;
    let log = store(&sim, &CLOUD, "tester");
    let mut acknowledged = Vec::new();
    for value in ["1", "2", "3"] {
        acknowledged.push(push(&sim, &log, put(&NOTES, "k", value, None)).await);
    }
    sim.declare(|declaration: &mut Declaration| declaration.logs = vec![CLOUD, GUEST, LAPTOP])
        .await;
    acknowledged.push(push(&sim, &log, put(&NOTES, "k", "4", None)).await);
    sim.settled().await;
    tokio::time::advance(QUIET).await;
    // The store the log began on is lost: the stores it grew to are a majority that holds all.
    sim.stop(&CLOUD).await;
    let survivor = store(&sim, &GUEST, "tester");
    let held = offsets(&sim, &survivor, &NOTES).await;
    assert!(
        acknowledged.iter().all(|offset| held.contains(offset)),
        "{held:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_store_reopened_from_its_directory_holds_what_it_acknowledged() {
    let (sim, _apps) = started(ONE_STORE).await;
    let mut acknowledged = Vec::new();
    for value in ["1", "2", "3"] {
        let log = store(&sim, &CLOUD, "tester");
        acknowledged.push(push(&sim, &log, put(&NOTES, "k", value, None)).await);
    }
    sim.reboot(&CLOUD).await;
    let log = store(&sim, &CLOUD, "tester");
    let events = events(&sim, &log, &NOTES).await;
    let held: Vec<u64> = events.iter().map(|event| u64::from(event.offset)).collect();
    assert_eq!(held, acknowledged);
    assert_eq!(
        events.last().and_then(|event| event.value.clone()),
        Some(bytes("3"))
    );
}

#[tokio::test(start_paused = true)]
async fn keep_newest_leaves_each_key_s_newest_event_and_keep_period_leaves_the_events_of_the_period()
 {
    let (sim, _apps) = started(STORES).await;
    let log = store(&sim, &CLOUD, "tester");
    let keyless = |topic: &TopicName, value: &str| put(topic, "", value, None);
    let appended = append(
        &sim,
        &log,
        vec![put(&STATES, "x", "1", None), put(&STATES, "y", "1", None)],
    )
    .await
    .expect("appended");
    let x1 = u64::from(appended.start);
    let x2 = push(&sim, &log, put(&STATES, "x", "2", None)).await;
    push(&sim, &log, keyless(&LINES, "old")).await;
    tokio::time::advance(Duration::from_secs(10)).await;
    let new = push(&sim, &log, keyless(&LINES, "new")).await;
    sim.declare(|declaration| {
        declaration.topics.insert(STATES, Retention::Compact);
        declaration.topics.insert(LINES, Retention::Period(5));
    })
    .await;
    let y = x1 + 1;
    sim.until(async || (offsets(&sim, &log, &STATES).await == [y, x2]).then_some(()))
        .await;
    sim.until(async || (offsets(&sim, &log, &LINES).await == [new]).then_some(()))
        .await;
    let appended = append(
        &sim,
        &log,
        vec![put(&STATES, "x", "3", None), keyless(&STATES, "line")],
    )
    .await
    .expect("appended");
    let x3 = u64::from(appended.start);
    assert_eq!(offsets(&sim, &log, &STATES).await, [y, x3, x3 + 1]);
}

#[tokio::test(start_paused = true)]
async fn a_wiped_store_that_returns_under_its_name_rejoins_and_holds_every_event() {
    let (sim, _apps) = started(STORES).await;
    let stores = [LAPTOP, GUEST, CLOUD];
    let mut acknowledged = Vec::new();
    // The first store and then the last is wiped: with no first declaration to initialise, each
    // waits to be added.
    for (wiped, third) in [(&stores[0], &stores[2]), (&stores[2], &stores[0])] {
        let other = store(&sim, &stores[1], "tester");
        acknowledged.push(push(&sim, &other, put(&NOTES, "before", "1", None)).await);
        sim.lose(wiped).await;
        sim.declare(|_| ()).await;
        acknowledged.push(push(&sim, &other, put(&NOTES, "after", "1", None)).await);
        assert_eq!(offsets(&sim, &other, &NOTES).await, acknowledged);
        // With another store stopped, the wiped one is part of the majority that answers.
        sim.stop(third).await;
        let rejoined = store(&sim, wiped, "tester");
        assert_eq!(offsets(&sim, &rejoined, &NOTES).await, acknowledged);
        sim.start(third).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_store_with_an_empty_directory_and_no_first_declaration_waits_to_be_added() {
    let (sim, _apps) = started(ONE_STORE).await;
    sim.declare(|_| ()).await;
    sim.lose(&CLOUD).await;
    sim.kernel(&CLOUD)
        .declare(sim.sign(&sim.declaration()))
        .expect("the store is handed it");
    let log = store(&sim, &CLOUD, "tester");
    for _ in 0..3 {
        let waiting = log.append(vec![put(&NOTES, "k", "1", None)]).await;
        assert_matches!(waiting, Err(ref error) if error.is_transient());
        tokio::time::advance(QUIET).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_subscription_yields_the_events_held_then_live_then_each_event_appended() {
    let (sim, _apps) = started(STORES).await;
    let log = store(&sim, &CLOUD, "tester");
    let first = push(&sim, &log, put(&NOTES, "k", "1", None)).await;
    let items: Arc<Mutex<Vec<Item>>> = Arc::default();
    let reading = {
        let (items, log) = (Arc::clone(&items), log.clone());
        tokio::spawn(async move {
            let mut events = Box::pin(log.subscribe(&NOTES, Offset::default()));
            while let Some(Ok(item)) = events.next().await {
                items.lock().expect("the items").push(item);
            }
        })
    };
    let held = async |count: usize| {
        sim.until(async || {
            let items = items.lock().expect("the items").clone();
            (items.len() >= count).then_some(items)
        })
        .await
    };
    let live = held(2).await;
    assert_matches!(&live[..], [Item::Record(record), Item::Live] if u64::from(record.offset) == first);
    tokio::time::advance(QUIET).await;
    assert_eq!(items.lock().expect("the items").len(), 2);
    let second = push(&sim, &log, put(&NOTES, "k", "2", None)).await;
    let items = held(3).await;
    reading.abort();
    assert_matches!(&items[2], Item::Record(record) if u64::from(record.offset) == second);
}

#[tokio::test(start_paused = true)]
async fn an_author_the_admit_refuses_is_answered_refused() {
    let (sim, _apps) = started(STORES).await;
    let log = store(&sim, &CLOUD, "tester");
    push(&sim, &log, put(&NOTES, "k", "1", None)).await;
    let stranger = log.by(Principal::Component(Placement {
        component: app("stranger"),
        host: CLOUD,
    }));
    let append = stranger.append(vec![put(&NOTES, "k", "2", None)]).await;
    assert_matches!(append, Err(Error::Refused { .. }));
    let read = stranger.get(&NOTES, "k").await;
    assert_matches!(read, Err(Error::Refused { .. }));
}
