//! `rest-server` on the test locket, each test named as the rule it states.
//!
//! `store` is the store host and `other` a second host; `log`, `blob` and the test's own component
//! run on both. `rest-server` runs on `store`, on a free port of loopback, declared with the memory
//! and grants its `component.toml` states; it is built first, by `nix/gate`, and read from
//! `target/wasm32-wasip3/release`. restic is not in the test locket: each test speaks restic's REST
//! protocol as restic does, accepting API v2, but where a test asks a list in v1.

mod common;

use std::io;
use std::net::Ipv4Addr;

use bytes::Bytes;
use common::{Probe, TEST, free, granted, place, source, until, within, worlds};
use http::header::{ACCEPT, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, HOST, RANGE};
use http::{HeaderMap, HeaderName, Method, StatusCode};
use http_body_util::{BodyExt as _, Full};
use hyper_util::rt::TokioIo;
use kernel::test::{Builder, Locket};
use schema::Hash;
use schema::blob::{BACKUP, Object};
use schema::declaration::{Setting, Use, World};
use tokio::net::TcpStream;

/// The store host, which runs `rest-server`.
const STORE: &str = "store";

/// The host beside it.
const OTHER: &str = "other";

/// The hosts.
const HOSTS: [&str; 2] = [STORE, OTHER];

/// The backend's component.
const REST_SERVER: &str = "rest-server";

/// The setting that holds the port the backend listens on.
const PORT: &str = "port";

/// API v2's media type, which restic accepts.
const V2: &str = "application/vnd.x.restic.rest.v2";

/// API v1's media type.
const V1: &str = "application/vnd.x.restic.rest.v1";

/// The media type of a file's bytes.
const FILE: &str = "binary/octet-stream";

/// A response: its status, its headers and its body.
type Answer = (StatusCode, HeaderMap, Bytes);

/// A test locket running `rest-server` on [`STORE`].
type Test = common::Test;

/// Returns the running test locket with `rest-server` on [`STORE`], as its `component.toml`
/// states with its setting [`PORT`] a free port, and `edit` applied to its builder.
async fn built(edit: impl FnOnce(Builder) -> Builder) -> Test {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let mut builder = Locket::builder().seed(17);
    for host in HOSTS {
        builder = builder.host(host);
    }
    builder = builder
        .stores(&[STORE])
        .native(&HOSTS, World::default(), |_, _| Probe)
        .edit(TEST, |test| {
            test.grants.topics = granted(&[(BACKUP, &[Use::Read])]);
        });
    let port = free().to_string();
    builder = place(
        builder,
        REST_SERVER,
        &source(REST_SERVER),
        &[STORE],
        &[(PORT, &port)],
    );
    let locket = edit(builder).build().await;
    within(60, locket.running()).await;
    let test = Test::new(locket, directory, ());
    let (status, ..) = until(|| test.ask(Method::HEAD, "/store/config", &[], Bytes::new())).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    test
}

impl Test {
    /// Returns the port the backend listens on: its setting [`PORT`].
    fn port(&self) -> u16 {
        let backend = &self.declaration.components[REST_SERVER];
        match backend.settings.get(PORT) {
            Some(Setting::Value(port)) => port.parse().expect("a port"),
            setting => panic!("no port: {setting:?}"),
        }
    }

    /// Sends `method` of `path` with `headers` and `body`, over a connection of its own, and
    /// returns the response.
    async fn ask(
        &self,
        method: Method,
        path: &str,
        headers: &[(HeaderName, &str)],
        body: Bytes,
    ) -> io::Result<Answer> {
        let tcp = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port())).await?;
        let handshake = hyper::client::conn::http1::handshake(TokioIo::new(tcp)).await;
        let (mut sender, connection) = handshake.map_err(io::Error::other)?;
        tokio::spawn(connection);
        let mut request = http::Request::builder()
            .method(method)
            .uri(path)
            .header(HOST, "127.0.0.1");
        for (name, value) in headers {
            request = request.header(name, *value);
        }
        let request = request.body(Full::new(body)).expect("a request");
        let response = sender
            .send_request(request)
            .await
            .map_err(io::Error::other)?;
        let (parts, body) = response.into_parts();
        let body = body.collect().await.map_err(io::Error::other)?.to_bytes();
        Ok((parts.status, parts.headers, body))
    }

    /// Returns the answer to `method` of `path` with no body, accepting API v2 as restic does.
    async fn send(&self, method: Method, path: &str) -> Answer {
        self.answer(method, path, &[(ACCEPT, V2)]).await
    }

    /// Returns the answer to `method` of `path` with `headers` and no body.
    async fn answer(&self, method: Method, path: &str, headers: &[(HeaderName, &str)]) -> Answer {
        within(60, self.ask(method, path, headers, Bytes::new()))
            .await
            .expect("an answer")
    }

    /// Saves `content` as the file `path`, and returns the status it is answered.
    async fn save(&self, path: &str, content: impl Into<Bytes>) -> StatusCode {
        let headers = [(ACCEPT, V2)];
        let asked = self.ask(Method::POST, path, &headers, content.into());
        within(60, asked).await.expect("an answer").0
    }

    /// Returns the answer to `GET path` with the header `Range: range`.
    async fn range(&self, path: &str, range: &str) -> Answer {
        self.answer(Method::GET, path, &[(ACCEPT, V2), (RANGE, range)])
            .await
    }

    /// Returns the object `name` of `locket:backup@1`.
    async fn object(&self, name: &str) -> Option<Object> {
        let value = self.newest(&BACKUP, name).await?;
        Some(schema::decode(&value).expect("an object event"))
    }
}

/// Returns the value of the header `name` of `headers`, where it is text.
fn header(headers: &HeaderMap, name: HeaderName) -> Option<&str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_created_repository_stores_its_config_and_answers_its_length_and_its_bytes() {
    let test = built(|builder| builder).await;
    for path in ["/store?create=true", "/store/?create=true"] {
        let (created, ..) = test.send(Method::POST, path).await;
        assert_eq!(created, StatusCode::OK, "{path}");
    }
    let config = Bytes::from_static(b"a repository's config");
    assert_eq!(
        test.save("/store/config", config.clone()).await,
        StatusCode::OK
    );
    let (status, headers, _) = test.send(Method::HEAD, "/store/config").await;
    assert_eq!(status, StatusCode::OK);
    let length = config.len().to_string();
    assert_eq!(header(&headers, CONTENT_LENGTH), Some(length.as_str()));
    let (status, headers, body) = test.send(Method::GET, "/store/config").await;
    assert_eq!((status, body), (StatusCode::OK, config));
    assert_eq!(header(&headers, CONTENT_TYPE), Some(FILE));
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_the_whole_repository_is_not_implemented() {
    let test = built(|builder| builder).await;
    assert_eq!(test.save("/store/config", "config").await, StatusCode::OK);
    for path in ["/store", "/store/"] {
        let (status, ..) = test.send(Method::DELETE, path).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{path}");
    }
    assert!(test.object("store/config").await.is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_the_object_of_its_path_below_the_host_s_name_and_is_read_whole_or_by_range() {
    let test = built(|builder| builder).await;
    let content = Bytes::from_static(b"0123456789");
    let path = "/store/data/0a1b2c";
    assert_eq!(test.save(path, content.clone()).await, StatusCode::OK);
    let object = test.object("store/data/0a1b2c").await;
    let expected = Object {
        hash: Hash::of(&content),
        size: 10,
    };
    assert_eq!(object, Some(expected));
    let (status, headers, body) = test.send(Method::GET, path).await;
    assert_eq!((status, body), (StatusCode::OK, content.clone()));
    assert_eq!(header(&headers, CONTENT_TYPE), Some(FILE));
    for (range, part, content_range) in [
        ("bytes=2-5", &content[2..=5], "bytes 2-5/10"),
        ("bytes=7-", &content[7..], "bytes 7-9/10"),
        ("bytes=-3", &content[7..], "bytes 7-9/10"),
    ] {
        let (status, headers, body) = test.range(path, range).await;
        assert_eq!(status, StatusCode::PARTIAL_CONTENT, "{range}");
        assert_eq!(&body[..], part, "{range}");
        assert_eq!(header(&headers, CONTENT_RANGE), Some(content_range));
        assert_eq!(header(&headers, CONTENT_TYPE), Some(FILE));
    }
    let (status, headers, _) = test.range(path, "bytes=10-").await;
    assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(header(&headers, CONTENT_RANGE), Some("bytes */10"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_names_each_file_of_its_type_with_its_size_and_no_other() {
    let test = built(|builder| builder).await;
    for (path, content) in [
        ("/store/data/a", "abc"),
        ("/store/data/b", "abcde"),
        ("/store/keys/k", "abcdefg"),
        ("/store/config", "config"),
    ] {
        assert_eq!(test.save(path, content).await, StatusCode::OK, "{path}");
    }
    let (status, headers, body) = test.send(Method::GET, "/store/data/").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header(&headers, CONTENT_TYPE), Some(V2));
    let listed: serde_json::Value = serde_json::from_slice(&body).expect("JSON");
    let expected = serde_json::json!([
        { "name": "a", "size": 3 },
        { "name": "b", "size": 5 },
    ]);
    assert_eq!(listed, expected);
    let (status, _, body) = test.send(Method::GET, "/store/locks/").await;
    assert_eq!((status, &body[..]), (StatusCode::OK, &b"[]"[..]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_asked_without_v2_s_media_type_names_each_file_of_its_type_in_v1() {
    let test = built(|builder| builder).await;
    for (path, content) in [
        ("/store/snapshots/a", "abc"),
        ("/store/snapshots/b", "abcde"),
        ("/store/index/i", "abcdefg"),
    ] {
        assert_eq!(test.save(path, content).await, StatusCode::OK, "{path}");
    }
    for headers in [&[(ACCEPT, V1)][..], &[]] {
        let (status, answered, body) = test.answer(Method::GET, "/store/snapshots/", headers).await;
        assert_eq!(status, StatusCode::OK, "{headers:?}");
        assert_eq!(header(&answered, CONTENT_TYPE), Some(V1), "{headers:?}");
        let listed: serde_json::Value = serde_json::from_slice(&body).expect("JSON");
        assert_eq!(listed, serde_json::json!(["a", "b"]), "{headers:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_file_is_not_found_and_its_object_is_removed() {
    let test = built(|builder| builder).await;
    let path = "/store/locks/l";
    assert_eq!(test.save(path, "lock").await, StatusCode::OK);
    assert!(test.object("store/locks/l").await.is_some());
    assert_eq!(test.send(Method::DELETE, path).await.0, StatusCode::OK);
    assert_eq!(test.send(Method::HEAD, path).await.0, StatusCode::NOT_FOUND);
    assert_eq!(test.send(Method::GET, path).await.0, StatusCode::NOT_FOUND);
    assert_eq!(test.object("store/locks/l").await, None);
    assert_eq!(
        test.send(Method::DELETE, path).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_larger_than_rest_server_s_memory_passes_through_it_both_ways() {
    const MEMORY: u64 = 32 << 20;
    let test = built(|builder| builder.edit(REST_SERVER, |backend| backend.memory = MEMORY)).await;
    let content: Vec<u8> = (0..50u32 << 20).map(|i| (i % 251) as u8).collect();
    let content = Bytes::from(content);
    let path = "/store/data/large";
    assert_eq!(test.save(path, content.clone()).await, StatusCode::OK);
    let object = test.object("store/data/large").await.expect("an object");
    assert!(object.size > MEMORY, "{}", object.size);
    assert_eq!(object.hash, Hash::of(&content));
    let (status, _, body) = test.send(Method::GET, path).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body == content, "the file is read back whole");
    let (status, _, body) = test.range(path, "bytes=41943040-").await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert!(
        body == content.slice(40 << 20..),
        "the file's tail is read back"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn another_host_s_repository_is_refused() {
    let test = built(|builder| builder).await;
    for (method, path) in [
        (Method::POST, "/other/?create=true"),
        (Method::DELETE, "/other"),
        (Method::HEAD, "/other/config"),
        (Method::GET, "/other/config"),
        (Method::POST, "/other/config"),
        (Method::GET, "/other/data/"),
        (Method::POST, "/other/data/a"),
        (Method::DELETE, "/other/keys/k"),
    ] {
        let (status, ..) = test.send(method.clone(), path).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
    }
    assert_eq!(test.object("other/config").await, None);
    assert_eq!(test.object("other/data/a").await, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_built_component_imports_and_exports_exactly_what_its_world_wit_states() {
    worlds(&[(REST_SERVER, source(REST_SERVER))]).await;
}
