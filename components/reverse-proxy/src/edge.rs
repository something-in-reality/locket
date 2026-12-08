//! The listeners. Port 443 reads each connection's ClientHello, and either splices the connection
//! to the address its name is passed through to, or terminates TLS and serves HTTP/1.1 or HTTP/2
//! by the ALPN negotiated, forwarding each request through the imported `wasi:http/handler`. Port
//! 80 redirects each request to `https`.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Context as _, anyhow, bail};
use bytes::Bytes;
use http::{Response, StatusCode, header};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt as _, Empty};
use hyper::body::Incoming;
use hyper::server::conn::{http1, http2};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use rustls::ServerConfig;
use rustls::server::Acceptor;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio_rustls::TlsAcceptor;
use wasip3::http_compat::{http_from_wasi_response, http_into_wasi_request};
use wasip3::sockets::types::TcpSocket;
use wit_bindgen::StreamReader;

use crate::forward;
use crate::tcp::{self, Replayed, Tcp};
use crate::tls::ACME_TLS;

/// The port of HTTPS.
const HTTPS: u16 = 443;

/// The port of HTTP, which redirects to HTTPS.
const HTTP: u16 = 80;

/// The body of a response `reverse-proxy` sends.
type Body = UnsyncBoxBody<Bytes, String>;

/// What every connection is served by.
#[derive(Debug)]
pub(crate) struct Edge {
    /// The TLS of port 443.
    pub(crate) config: Arc<ServerConfig>,
    /// The names passed through, with the address of each.
    pub(crate) passed: BTreeMap<String, SocketAddr>,
    /// The name a person signs in at, where the declaration has one.
    pub(crate) sign_in: RefCell<Option<String>>,
}

/// Serves ports 443 and 80 on every address until a listener fails.
///
/// # Errors
///
/// Returns an error where a port cannot be listened on, or its listener ends.
pub(crate) async fn serve(edge: Rc<Edge>) -> anyhow::Result<()> {
    let [https4, https6] = tcp::listen(HTTPS).context("port 443 unavailable")?;
    let [http4, http6] = tcp::listen(HTTP).context("port 80 unavailable")?;
    futures::future::try_join_all([
        accept(https4, Rc::clone(&edge), HTTPS),
        accept(https6, Rc::clone(&edge), HTTPS),
        accept(http4, Rc::clone(&edge), HTTP),
        accept(http6, edge, HTTP),
    ])
    .await?;
    Ok(())
}

/// Serves each connection `listener` accepts on `port`, each as a task of its own.
async fn accept(
    mut listener: StreamReader<TcpSocket>,
    edge: Rc<Edge>,
    port: u16,
) -> anyhow::Result<()> {
    while let Some(socket) = listener.next().await {
        let edge = Rc::clone(&edge);
        wit_bindgen::spawn_local(async move {
            let served = match port {
                HTTPS => https(Tcp::new(socket), edge).await,
                _ => http(Tcp::new(socket)).await,
            };
            if let Err(error) = served {
                eprintln!("connection on port {port} ended: {error:#}");
            }
        });
    }
    bail!("listener on port {port} ended")
}

/// Serves a connection to port 443.
async fn https(mut tcp: Tcp, edge: Rc<Edge>) -> anyhow::Result<()> {
    // The ClientHello, read without terminating: its bytes are kept to be replayed.
    let mut acceptor = Acceptor::default();
    let mut read = Vec::new();
    let hello = loop {
        let mut chunk = [0; 4096];
        let length = tcp.read(&mut chunk).await?;
        if length == 0 {
            return Ok(());
        }
        read.extend_from_slice(&chunk[..length]);
        let mut rest = &chunk[..length];
        while !rest.is_empty() {
            if acceptor.read_tls(&mut rest)? == 0 {
                bail!("ClientHello too large");
            }
        }
        match acceptor.accept() {
            Ok(Some(accepted)) => break accepted,
            Ok(None) => {}
            Err((refused, _)) => return Err(refused).context("invalid ClientHello"),
        }
    };
    let name = hello
        .client_hello()
        .server_name()
        .map(str::to_ascii_lowercase);
    if let Some(&address) = name.and_then(|name| edge.passed.get(&name)) {
        return splice(tcp, read, address).await;
    }

    let replayed = Replayed {
        read,
        position: 0,
        inner: tcp,
    };
    let mut tls = TlsAcceptor::from(Arc::clone(&edge.config))
        .accept(replayed)
        .await
        .context("handshake failed")?;
    let alpn = tls.get_ref().1.alpn_protocol().map(<[u8]>::to_vec);
    let service = service_fn(move |request: http::Request<Incoming>| {
        let edge = Rc::clone(&edge);
        async move { Ok::<_, Infallible>(send(request, &edge).await) }
    });
    match alpn.as_deref() {
        // The handshake is the challenge's answer.
        Some(ACME_TLS) => Ok(tls.shutdown().await?),
        Some(b"h2") => Ok(http2::Builder::new(Spawn)
            .serve_connection(TokioIo::new(tls), service)
            .await?),
        _ => Ok(http1::Builder::new()
            .serve_connection(TokioIo::new(tls), service)
            .await?),
    }
}

/// Splices `client`, whose first bytes were `read`, to `address`, both ways.
async fn splice(mut client: Tcp, read: Vec<u8>, address: SocketAddr) -> anyhow::Result<()> {
    let mut upstream = tcp::connect(address)
        .await
        .with_context(|| format!("{address} unreachable"))?;
    upstream.write_all(&read).await?;
    upstream.flush().await?;
    tokio::io::copy_bidirectional(&mut client, &mut upstream).await?;
    Ok(())
}

/// Sends `request` through the imported `wasi:http/handler`, its body streamed both ways, and
/// returns its response, or the redirect to sign in that a `401` to a browser becomes.
async fn send(request: http::Request<Incoming>, edge: &Edge) -> Response<Body> {
    let Some(request) = forward::forwarded(request) else {
        return answer(StatusCode::BAD_REQUEST);
    };
    let url = request.uri().clone();
    let page = forward::page(request.headers());
    let response = async {
        let failed = |code| anyhow!("{code:?}");
        let request = http_into_wasi_request(request).map_err(failed)?;
        let response = crate::handler::handle(request).await.map_err(failed)?;
        http_from_wasi_response(response).map_err(failed)
    };
    let response = match response.await {
        Ok(response) => response,
        Err(error) => {
            eprintln!("request to {url} failed: {error:#}");
            return answer(StatusCode::BAD_GATEWAY);
        }
    };
    let sign_in = edge.sign_in.borrow().clone();
    if let Some(location) = forward::redirect(response.status(), page, &url, sign_in.as_deref()) {
        let mut response = answer(StatusCode::SEE_OTHER);
        response.headers_mut().insert(header::LOCATION, location);
        return response;
    }
    response.map(|body| body.map_err(|code| format!("{code:?}")).boxed_unsync())
}

/// Serves a connection to port 80: redirects each request to its `https` URL.
async fn http(tcp: Tcp) -> anyhow::Result<()> {
    let service = service_fn(|request: http::Request<Incoming>| {
        let response = match forward::secure(&request) {
            Some(url) => {
                let mut response = answer(StatusCode::PERMANENT_REDIRECT);
                let location = header::HeaderValue::try_from(url.to_string())
                    .expect("a URI makes a header value");
                response.headers_mut().insert(header::LOCATION, location);
                response
            }
            None => answer(StatusCode::BAD_REQUEST),
        };
        std::future::ready(Ok::<_, Infallible>(response))
    });
    Ok(http1::Builder::new()
        .serve_connection(TokioIo::new(tcp), service)
        .await?)
}

/// Returns an empty response of `status`.
fn answer(status: StatusCode) -> Response<Body> {
    let body = Empty::new().map_err(|never: Infallible| -> String { match never {} });
    let mut response = Response::new(body.boxed_unsync());
    *response.status_mut() = status;
    response
}

/// hyper's executor for HTTP/2's streams: tasks of the component.
#[derive(Debug, Clone, Copy)]
struct Spawn;

impl<F> hyper::rt::Executor<F> for Spawn
where
    F: Future + 'static,
    F::Output: 'static,
{
    fn execute(&self, future: F) {
        wit_bindgen::spawn_local(future);
    }
}
