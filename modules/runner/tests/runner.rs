//! The app template and the test app under the runner, in a locket in process: the template's
//! page answered on `locket/http/1`; the test app's state on the log under its prefix, and its
//! watcher's derived bucket holding each entry's effect once across a restart; a watcher's entry
//! committed once when the runner stops while it handles it; and a component that imports what it
//! is not granted refused.

use std::path::PathBuf;
use std::time::Duration;

use client::Client;
use client::control::{Grant, Prefix};
use client::identity::{Credential, EndpointId, Unit};
use client::log::Topic;
use client::test_utils::Locket;
use futures_util::StreamExt as _;
use http::{Method, Request};
use http_body_util::{BodyExt as _, Full};
use hyper_util::rt::TokioIo;
use runner::{Config, Error, Outgoing, Runner};

/// The app template's component, as its own flake builds it.
const TEMPLATE: &str = env!("LOCKET_RUNNER_TEMPLATE");

/// The test app's component, as its own flake builds it.
const APP: &str = env!("LOCKET_RUNNER_APP");

/// The host name the app answers.
const HOST: &str = "site.example";

/// The longest a test waits for the runner to reach a state.
const WAIT: Duration = Duration::from_secs(30);

/// Returns the configuration running `component` as app `site`, watching its own bucket where
/// `watch` holds.
fn config(component: &str, watch: bool) -> Config {
    let watch = if watch { "watch = [\"\"]\n" } else { "" };
    format!("[apps.site]\ncomponent = {component:?}\ningress = [{HOST:?}]\n{watch}")
        .parse()
        .expect("a configuration")
}

/// Returns the unit `runner` of `locket`, granted the app's prefix and serving its HTTP, and its
/// credential.
fn unit(locket: &Locket) -> (client::control::Unit, Credential<Unit>) {
    let grant = Grant {
        append: vec![Prefix::from_static("site")],
        read: Vec::new(),
        serves: vec![runner::ALPN],
    };
    locket.unit("runner", grant)
}

/// Sends `method` to `path` with `body` from the locket's host to `runner` on its ALPN, and
/// returns the answer.
async fn answer(
    locket: &Locket,
    runner: EndpointId,
    method: Method,
    path: &str,
    body: &str,
) -> http::Response<String> {
    let connection = locket.host().connect(runner, &runner::ALPN).await;
    let connection = connection.expect("a connection to the runner");
    let (send, receive) = connection.open_bi().await.expect("a stream");
    let stream = TokioIo::new(tokio::io::join(receive, send));
    let (mut sender, connection) = hyper::client::conn::http1::handshake(stream)
        .await
        .expect("an HTTP/1.1 connection");
    tokio::spawn(connection);
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(http::header::HOST, HOST)
        .body(Full::new(client::Bytes::copy_from_slice(body.as_bytes())))
        .expect("a request");
    let response = sender.send_request(request).await.expect("an answer");
    let (parts, body) = response.into_parts();
    let body = body.collect().await.expect("a body").to_bytes();
    http::Response::from_parts(parts, String::from_utf8_lossy(&body).into_owned())
}

/// Sends `method` to `path` with `body` as [`answer`] does, and returns the answer's status and
/// body.
async fn send(
    locket: &Locket,
    runner: EndpointId,
    method: Method,
    path: &str,
    body: &str,
) -> (u16, String) {
    let answer = answer(locket, runner, method, path, body).await;
    (answer.status().as_u16(), answer.into_body())
}

/// Returns `GET path`'s body once `done` holds of it, or panics after [`WAIT`].
async fn until(
    locket: &Locket,
    runner: EndpointId,
    path: &str,
    done: impl Fn(&str) -> bool,
) -> String {
    let polled = async {
        loop {
            let (_, body) = send(locket, runner, Method::GET, path, "").await;
            if done(&body) {
                return body;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(WAIT, polled)
        .await
        .expect("the state in time")
}

// The app template loads as its options state it and answers its page at `/` alone, as HTML.
#[tokio::test(flavor = "multi_thread")]
async fn the_template_serves_its_page() {
    let locket = Locket::new().await;
    let (declared, credential) = unit(&locket);
    locket.declare([declared]).await;
    let builder = Client::builder(credential).loopback(locket.network());
    let runner = Runner::connect(builder, config(TEMPLATE, false)).await;
    let runner = runner.expect("the runner");
    let id = EndpointId::from(runner.client().id());

    let page = answer(&locket, id, Method::GET, "/", "").await;
    assert_eq!(page.status(), 200);
    assert_eq!(
        page.headers()[http::header::CONTENT_TYPE],
        "text/html; charset=utf-8"
    );
    assert!(page.body().contains("<title>app-template</title>"));
    let (status, _) = send(&locket, id, Method::GET, "/missing", "").await;
    assert_eq!(status, 404);
}

// The test app answers HTTP through the runner: a write in one request is read by the next, its
// entries are on the log under its prefix, and its watcher derives each item once, across a
// restart of the runner while it handles them.
#[tokio::test(flavor = "multi_thread")]
async fn the_app_serves_its_table_and_derives_each_entry_once() {
    let locket = Locket::new().await;
    let (declared, credential) = unit(&locket);
    locket.declare([declared]).await;
    let connect = |credential| {
        let builder = Client::builder(credential).loopback(locket.network());
        Runner::connect(builder, config(APP, true))
    };
    let runner = connect(credential).await.expect("the runner");
    let id = EndpointId::from(runner.client().id());

    assert_eq!(
        send(&locket, id, Method::POST, "/", "one").await,
        (200, "1\n".into())
    );
    let listed = send(&locket, id, Method::GET, "/", "").await;
    assert_eq!(listed, (200, "count: 1\none\n".into()));
    let (status, _) = send(&locket, id, Method::GET, "/missing", "").await;
    assert_eq!(status, 404);

    let topic: Topic = "site/default".parse().expect("a topic");
    let table = runner
        .client()
        .log()
        .table(topic)
        .await
        .expect("the app's table");
    assert_eq!(table.keys(), ["count", "item/00000000000000000001"]);
    until(&locket, id, "/derived", |body| body == "seen: 1\nONE\n").await;

    for item in ["two", "three", "four", "five"] {
        send(&locket, id, Method::POST, "/", item).await;
    }
    drop(runner);
    let runner = connect(unit(&locket).1).await.expect("the runner again");
    let id = EndpointId::from(runner.client().id());
    let derived = until(&locket, id, "/derived", |body| {
        body.starts_with("seen: 5\n")
    })
    .await;
    assert_eq!(derived, "seen: 5\nONE\nTWO\nTHREE\nFOUR\nFIVE\n");
    // The watcher handles entries in the log's order: an item derived again precedes the next.
    send(&locket, id, Method::POST, "/", "six").await;
    let derived = until(&locket, id, "/derived", |body| body.ends_with("SIX\n")).await;
    assert_eq!(derived, "seen: 6\nONE\nTWO\nTHREE\nFOUR\nFIVE\nSIX\n");
}

/// A watcher of `signal/items` that adds one to `handled` in its bucket `default` for each entry,
/// then waits until `signal/go` holds the entry's key.
const COUNTER: &str = r#"
(component $C
  (import "wasi:keyvalue/store@0.2.0-draft" (instance $store
    (export "bucket" (type $bucket (sub resource)))
    (type $variant (variant (case "no-such-store") (case "access-denied") (case "other" string)))
    (export "error" (type $error (eq $variant)))
    (export "open" (func (param "identifier" string) (result (result (own $bucket) (error $error)))))
    (export "[method]bucket.exists"
      (func (param "self" (borrow $bucket)) (param "key" string) (result (result bool (error $error)))))))
  (alias export $store "bucket" (type $bucket))
  (alias export $store "error" (type $error))
  (import "wasi:keyvalue/atomics@0.2.0-draft" (instance $atomics
    (alias outer $C $bucket (type $bucket))
    (alias outer $C $error (type $error))
    (export "increment" (func (param "bucket" (borrow $bucket)) (param "key" string) (param "delta" u64)
      (result (result u64 (error $error)))))))
  (core module $libc
    (memory (export "memory") 1)
    (global $heap (mut i32) (i32.const 1024))
    (func (export "realloc") (param i32 i32 i32 i32) (result i32)
      (local $at i32)
      (local.set $at (i32.and (i32.add (global.get $heap) (i32.sub (local.get 2) (i32.const 1)))
        (i32.sub (i32.const 0) (local.get 2))))
      (global.set $heap (i32.add (local.get $at) (local.get 3)))
      (local.get $at)))
  (core instance $libc (instantiate $libc))
  (alias core export $libc "memory" (core memory $memory))
  (alias core export $libc "realloc" (core func $realloc))
  (core func $open (canon lower (func $store "open") (memory $memory) (realloc $realloc)))
  (core func $exists
    (canon lower (func $store "[method]bucket.exists") (memory $memory) (realloc $realloc)))
  (core func $increment
    (canon lower (func $atomics "increment") (memory $memory) (realloc $realloc)))
  (core module $watcher
    (import "libc" "memory" (memory 1))
    (import "kv" "open" (func $open (param i32 i32 i32)))
    (import "kv" "exists" (func $exists (param i32 i32 i32 i32)))
    (import "kv" "increment" (func $increment (param i32 i32 i32 i64 i32)))
    (data (i32.const 16) "handled")
    (data (i32.const 32) "signal/go")
    (func $open-bucket (param i32 i32) (result i32)
      (call $open (local.get 0) (local.get 1) (i32.const 0))
      (if (i32.load8_u (i32.const 0)) (then unreachable))
      (i32.load (i32.const 4)))
    (func (export "on-set") (param i32 i32 i32 i32 i32)
      (local $go i32)
      (call $increment (call $open-bucket (i32.const 48) (i32.const 0))
        (i32.const 16) (i32.const 7) (i64.const 1) (i32.const 0))
      (if (i32.load8_u (i32.const 0)) (then unreachable))
      (local.set $go (call $open-bucket (i32.const 32) (i32.const 9)))
      (loop $wait
        (call $exists (local.get $go) (local.get 1) (local.get 2) (i32.const 0))
        (if (i32.load8_u (i32.const 0)) (then unreachable))
        (br_if $wait (i32.eqz (i32.load8_u (i32.const 4))))))
    (func (export "on-delete") (param i32 i32 i32)))
  (core instance $watcher (instantiate $watcher
    (with "libc" (instance $libc))
    (with "kv" (instance
      (export "open" (func $open))
      (export "exists" (func $exists))
      (export "increment" (func $increment))))))
  (func $on-set (param "bucket" (own $bucket)) (param "key" string) (param "value" (list u8))
    (canon lift (core func $watcher "on-set") (memory $memory) (realloc $realloc)))
  (func $on-delete (param "bucket" (own $bucket)) (param "key" string)
    (canon lift (core func $watcher "on-delete") (memory $memory) (realloc $realloc)))
  (instance $exported (export "on-set" (func $on-set)) (export "on-delete" (func $on-delete)))
  (export "wasi:keyvalue/watcher@0.2.0-draft" (instance $exported)))
"#;

/// Returns once `table`'s topic holds an entry setting `key` to `value`, or panics after
/// [`WAIT`].
async fn holds(table: &client::log::Table, key: &str, value: &[u8]) {
    let mut entries = table.entries(None);
    let held = async {
        loop {
            let next = entries.next().await.expect("the topic's entries");
            let (_, entry) = next.expect("an entry");
            if entry.key == key && entry.value.as_deref() == Some(value) {
                return;
            }
        }
    };
    tokio::time::timeout(WAIT, held)
        .await
        .expect("the value in time");
}

// A watcher's writes are committed once with its position: the runner dropped while a watcher
// handles an entry, the next runner hands it the entry again and counts it once.
#[tokio::test(flavor = "multi_thread")]
async fn an_entry_handled_as_the_runner_stops_is_committed_once() {
    let locket = Locket::new().await;
    let grant = |append: &'static str, read: Vec<Prefix>| Grant {
        append: vec![Prefix::from_static(append)],
        read,
        serves: vec![runner::ALPN],
    };
    let runner_grant = || grant("counter", vec![Prefix::from_static("signal")]);
    let (counter, credential) = locket.unit("runner", runner_grant());
    let (signal, signal_credential) = locket.unit("signal", grant("signal", Vec::new()));
    locket.declare([counter, signal]).await;
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join("counter.wasm");
    std::fs::write(&path, wat::parse_str(COUNTER).expect("a component")).expect("the file");
    let config = format!(
        "[apps.counter]\ncomponent = {path:?}\nwatch = [\"signal/items\"]\nread = [\"signal\"]\n"
    );
    let connect = |credential| {
        let builder = Client::builder(credential).loopback(locket.network());
        Runner::connect(builder, config.parse().expect("a configuration"))
    };
    let signal = Client::builder(signal_credential).loopback(locket.network());
    let signal = signal.connect().await.expect("the unit `signal`");
    let table = async |client: &Client, topic: &str| {
        let topic = topic.parse().expect("a topic");
        client.log().table(topic).await.expect("a table")
    };
    let items = table(&signal, "signal/items").await;
    let go = table(&signal, "signal/go").await;

    let runner = connect(credential).await.expect("the runner");
    let counted = table(runner.client(), "counter/default").await;
    items.set("a", "".into()).await.expect("an item");
    items.set("b", "".into()).await.expect("an item");
    go.set("a", "".into()).await.expect("a release");
    holds(&counted, "handled", b"1").await;
    // The watcher counts `b` and waits for its release. No record marks that it has begun, as
    // its writes are committed with its position alone: the wait makes a stop while it handles
    // `b` likely, and the rule holds either way.
    tokio::time::sleep(Duration::from_millis(200)).await;
    drop(runner);

    let runner = connect(locket.unit("runner", runner_grant()).1).await;
    let runner = runner.expect("the runner again");
    let positions = table(runner.client(), "counter").await;
    go.set("b", "".into()).await.expect("a release");
    let c = items.set("c", "".into()).await.expect("an item");
    go.set("c", "".into()).await.expect("a release");
    // Entries are handled in order: once `c`'s position is committed, `b` is counted for good.
    holds(&positions, "signal/items", &u64::from(c).to_be_bytes()).await;
    let counted = table(runner.client(), "counter/default").await;
    assert_eq!(counted.get("handled").as_deref(), Some(&b"3"[..]));
}

/// Writes the component `text` writes to a file, and returns the configuration of app `app` of
/// it, granted `outgoing`.
fn component(directory: &tempfile::TempDir, text: &str, outgoing: &str) -> Config {
    let path: PathBuf = directory.path().join("component.wasm");
    std::fs::write(&path, wat::parse_str(text).expect("a component")).expect("the file");
    format!("[apps.app]\ncomponent = {path:?}\noutgoing = [{outgoing}]\n")
        .parse()
        .expect("a configuration")
}

// `check` refuses a component that imports an interface its options do not grant, or one the
// runner does not implement, naming the import, and loads it once granted, as it loads one that
// imports what the runner implements.
#[test]
fn check_refuses_what_is_not_granted() {
    let directory = tempfile::tempdir().expect("a directory");
    let client = r#"(component (import "wasi:http/client@0.3.0" (instance)))"#;
    let refused = runner::check(&component(&directory, client, ""));
    assert!(
        matches!(&refused, Err(Error::Ungranted { import, grant: Outgoing::Http, .. }) if import == "wasi:http/client@0.3.0"),
        "{refused:?}"
    );
    runner::check(&component(&directory, client, "\"http\"")).expect("granted");
    let blobs = r#"(component
      (import "wasi:io/streams@0.2.2" (instance))
      (import "wasi:blobstore/blobstore@0.2.0-draft" (instance)))"#;
    runner::check(&component(&directory, blobs, "")).expect("implemented");
    let files = r#"(component (import "wasi:filesystem/types@0.3.0" (instance)))"#;
    let refused = runner::check(&component(&directory, files, ""));
    assert!(
        matches!(&refused, Err(Error::Unimplemented { import, .. }) if import == "wasi:filesystem/types@0.3.0"),
        "{refused:?}"
    );
    let watcher = "[apps.app]\ncomponent = \"/dev/null\"\nwatch = [\"notes\"]";
    let refused = runner::check(&watcher.parse().expect("a configuration"));
    assert!(matches!(refused, Err(Error::Compile { .. })), "{refused:?}");
}
