//! The template app under the runner, in a locket in process: its HTTP answered on `locket/http/1`,
//! its state on the log under its prefix, its watcher's derived bucket holding each entry's
//! effect once across a restart, and a component that imports what it is not granted refused.

use std::path::PathBuf;
use std::time::Duration;

use client::Client;
use client::control::{Grant, Prefix};
use client::identity::{Credential, EndpointId, Unit};
use client::log::Topic;
use client::test_utils::Locket;
use http::{Method, Request};
use http_body_util::{BodyExt as _, Full};
use hyper_util::rt::TokioIo;
use runner::{Config, Error, Outgoing, Runner};

/// The template's component, as its own flake builds it.
const TEMPLATE: &str = env!("LOCKET_RUNNER_TEMPLATE");

/// The host name the template answers.
const HOST: &str = "site.example";

/// The longest a test waits for the runner to reach a state.
const WAIT: Duration = Duration::from_secs(30);

/// Returns the configuration running the template as app `site`, watching its own bucket.
fn config() -> Config {
    format!("[apps.site]\ncomponent = {TEMPLATE:?}\ningress = [{HOST:?}]\nwatch = [\"\"]\n")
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
/// returns the answer's status and body.
async fn send(
    locket: &Locket,
    runner: EndpointId,
    method: Method,
    path: &str,
    body: &str,
) -> (u16, String) {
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
    let status = response.status().as_u16();
    let body = response.into_body().collect().await.expect("a body");
    (
        status,
        String::from_utf8_lossy(&body.to_bytes()).into_owned(),
    )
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

// The template answers HTTP through the runner: a write in one request is read by the next, its
// entries are on the log under its prefix, and its watcher derives each item once, across a
// restart of the runner while it handles them.
#[tokio::test(flavor = "multi_thread")]
async fn the_template_serves_its_table_and_derives_each_entry_once() {
    let locket = Locket::new().await;
    let (declared, credential) = unit(&locket);
    locket.declare([declared]).await;
    let connect = |credential| {
        let builder = Client::builder(credential).loopback(locket.network());
        Runner::connect(builder, config())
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
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (_, again) = send(&locket, id, Method::GET, "/derived", "").await;
    assert_eq!(again, derived);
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
// runner does not implement, naming the import, and loads it once granted.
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
