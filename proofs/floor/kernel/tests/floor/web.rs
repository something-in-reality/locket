//! The web: an `http::Request` handed to `middleware`'s exported handler, its imported handler
//! routed by authority to `service`'s, which the kernel names the caller to; and
//! `wasi:http/client` limited to a grant's hosts.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use floor::web::{self, CALLER, Client, Handler, HttpRequest, Router, Routes};
use http::header::HOST;
use http_body::Frame;
use http_body_util::{BodyExt as _, Empty, StreamBody};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::mpsc;
use wasmtime_wasi::WasiCtx;
use wasmtime_wasi_http::WasiBody;

/// The name `service` holds.
const NAME: &str = "site.example";

/// The caller the kernel names for a request `middleware` forwards.
const MIDDLEWARE: &str = "component:middleware@local";

/// Awaits `future`, failing past ten seconds.
async fn soon<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .expect("in time")
}

/// Starts `service`, which holds [`NAME`], and `middleware`, whose import routes to it; returns
/// `middleware`'s handler.
async fn chain() -> Handler {
    let service = Arc::new(super::start("service", super::state(WasiCtx::builder().build())).await);
    let service = Handler::new(service).await.expect("`service` exports a handler");
    let routes = Routes::default();
    routes.write().expect("the routes").insert(NAME.to_owned(), service);
    let mut state = super::state(WasiCtx::builder().build());
    state.router = Router {
        routes,
        caller: MIDDLEWARE.to_owned(),
    };
    let middleware = Arc::new(super::start("middleware", state).await);
    Handler::new(middleware).await.expect("`middleware` exports a handler")
}

/// Returns a request to [`NAME`] with `body`, stating a caller of its own.
fn request(body: WasiBody) -> HttpRequest {
    http::Request::post(format!("http://{NAME}/echo"))
        .header(HOST, NAME)
        .header(CALLER, "forged-inbound")
        .body(body)
        .expect("a request")
}

/// Reads frames of `body` into `seen` until it ends with `until`.
async fn read_until(body: &mut WasiBody, seen: &mut String, until: &str) {
    while !seen.ends_with(until) {
        let frame = soon(body.frame()).await.expect("a frame").expect("a body");
        let data = frame.into_data().expect("data");
        seen.push_str(std::str::from_utf8(&data).expect("text"));
    }
}

// A request's body streams through `middleware` to `service` and back while it is still being
// sent; `service` sees the middleware's header and the caller the kernel names, not the one the
// request or the middleware stated.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_streams_through_the_middleware_to_the_name() {
    let gateway = chain().await;
    let (chunks, received) = mpsc::channel::<Bytes>(1);
    let frames = futures::stream::unfold(received, |mut received| async move {
        let chunk = received.recv().await?;
        Some((Ok(Frame::data(chunk)), received))
    });
    let body = StreamBody::new(frames).boxed_unsync();
    let response = soon(web::serve(&gateway, request(body), "nobody")).await;
    let response = response.expect("the chain answers");
    assert_eq!(response.status(), http::StatusCode::OK);

    let mut body = response.into_body();
    let mut seen = String::new();
    read_until(&mut body, &mut seen, "\n").await;
    assert_eq!(seen, format!("caller={MIDDLEWARE} middleware=1 answered=1\n"));
    for chunk in ["one;", "two;", "three;"] {
        chunks.send(Bytes::from(chunk)).await.expect("the body is read");
        read_until(&mut body, &mut seen, chunk).await;
    }
    drop(chunks);
    let rest = soon(body.collect()).await.expect("the body ends");
    assert!(rest.to_bytes().is_empty());
}

// Requests in flight at once are answered by one instance of each component: `service` counts
// each of them once.
#[tokio::test(flavor = "multi_thread")]
async fn one_instance_answers_every_request() {
    let gateway = chain().await;
    let answers = futures::future::join_all((0..8).map(|_| async {
        let empty = Empty::new().map_err(|never| match never {}).boxed_unsync();
        let response = web::serve(&gateway, request(empty), "nobody").await;
        let body = response.expect("the chain answers").into_body().collect().await;
        String::from_utf8(body.expect("a body").to_bytes().to_vec()).expect("text")
    }));
    let mut answered: Vec<u32> = soon(answers)
        .await
        .iter()
        .map(|line| {
            let count = line.trim_end().rsplit_once("answered=").expect("a count").1;
            count.parse().expect("a number")
        })
        .collect();
    answered.sort_unstable();
    assert_eq!(answered, (1..=8).collect::<Vec<_>>());
}

// `wasi:http/client` reaches a host its grant lists, and is denied another by the client's
// `WasiHttpHooks::send_request`.
#[tokio::test(flavor = "multi_thread")]
async fn the_client_reaches_only_the_hosts_granted() {
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a server");
    let port = server.local_addr().expect("its address").port();
    tokio::spawn(async move {
        while let Ok((mut connection, _)) = server.accept().await {
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                if connection.read(&mut byte).await.unwrap_or(0) == 0 {
                    break;
                }
                request.push(byte[0]);
            }
            let response = b"HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n";
            let _ = connection.write_all(response).await;
        }
    });

    let mut state = super::state(WasiCtx::builder().build());
    state.client = Client {
        hosts: vec!["127.0.0.1".to_owned()],
    };
    let instance = super::start("client", state).await;
    let fetch = instance.func::<(String,), (Result<u16, String>,)>("fetch").await.expect("`fetch`");
    let fetched = soon(instance.call_func(fetch, (format!("http://127.0.0.1:{port}/"),))).await;
    let (granted,) = fetched.expect("the guest answers");
    assert_eq!(granted, Ok(204));
    let fetched = soon(instance.call_func(fetch, ("http://example.org/".to_owned(),))).await;
    let (denied,) = fetched.expect("the guest answers");
    assert!(matches!(&denied, Err(code) if code.contains("HttpRequestDenied")), "{denied:?}");
}
