//! The listeners, on every address of both families. A connection to the HTTPS port is read as
//! far as its ClientHello's name: a name passed through is spliced, bytes untouched, to its
//! address; any other is terminated, refused in the handshake where no certificate is served for
//! it, and served as HTTP/1.1 or HTTP/2 by the ALPN negotiated, each request handed to the
//! imported `wasi:http/handler`. The HTTP port redirects each request to HTTPS.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::rc::Rc;
use std::sync::Arc;

use bytes::Bytes;
use http::{Response, StatusCode, header};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt as _, Empty};
use hyper::body::Incoming;
use hyper::server::conn::{http1, http2};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use locket::guest::tcp::{Listener, Tcp};
use rustls::ServerConfig;
use rustls::server::Acceptor;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio_rustls::TlsAcceptor;
use wasip3::http::types::ErrorCode;
use wasip3::http_compat::{IncomingResponseBody, http_from_wasi_response, http_into_wasi_request};

use crate::Error;
use crate::bindings::wasi::http::handler;
use crate::forward;
use crate::tls::ACME_TLS;

/// The body of a response `reverse-proxy` sends.
type Body = UnsyncBoxBody<Bytes, String>;

/// The ports the edge listens on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Ports {
    /// The port of HTTPS.
    pub(crate) https: u16,
    /// The port of HTTP, which redirects to HTTPS.
    pub(crate) http: u16,
}

/// What every connection is served by.
#[derive(Debug)]
pub(crate) struct Edge {
    config: Arc<ServerConfig>,
    passed: BTreeMap<String, SocketAddr>,
    sign_in: RefCell<Option<String>>,
}

impl Edge {
    /// Returns the edge that terminates TLS by `config` and passes through the names `passed`
    /// lists to their addresses.
    pub(crate) fn new(config: Arc<ServerConfig>, passed: BTreeMap<String, SocketAddr>) -> Edge {
        Edge {
            config,
            passed,
            sign_in: RefCell::new(None),
        }
    }

    /// Sets the name a `401` to a browser is redirected to; none where `None`.
    pub(crate) fn sign_in(&self, name: Option<String>) {
        *self.sign_in.borrow_mut() = name;
    }

    /// Serves `ports` on every address of both families until a listener ends, and returns why
    /// it stopped: [`Error::Listen`] where a port cannot be listened on, and [`Error::Ended`]
    /// where a listener ends.
    pub(crate) async fn serve(self: Rc<Self>, ports: Ports) -> Error {
        let mut listening = Vec::new();
        for port in [ports.https, ports.http] {
            for ip in [Ipv4Addr::UNSPECIFIED.into(), Ipv6Addr::UNSPECIFIED.into()] {
                match Listener::bind(SocketAddr::new(ip, port)) {
                    Ok(listener) => listening.push(Rc::clone(&self).accept(listener, port, ports)),
                    Err(source) => return Error::Listen { port, source },
                }
            }
        }
        futures::future::select_all(listening.into_iter().map(Box::pin))
            .await
            .0
    }

    /// Serves each connection `listener` accepts on `port`, each as a task of its own, until the
    /// listener ends.
    async fn accept(self: Rc<Self>, mut listener: Listener, port: u16, ports: Ports) -> Error {
        while let Some(tcp) = listener.accept().await {
            let edge = Rc::clone(&self);
            wit_bindgen::spawn_local(async move {
                let served = if port == ports.https {
                    edge.https(tcp).await
                } else {
                    http(tcp).await
                };
                if let Err(error) = served {
                    eprintln!(
                        "connection on port {port} ended: {}",
                        locket::Report::new(&error)
                    );
                }
            });
        }
        Error::Ended(port)
    }

    /// Serves a connection to the HTTPS port.
    async fn https(self: Rc<Self>, mut tcp: Tcp) -> Result<(), Error> {
        let name = hello(&mut tcp).await?;
        if let Some(&address) = name.and_then(|name| self.passed.get(&name)) {
            return splice(tcp, address).await;
        }
        let accept = TlsAcceptor::from(Arc::clone(&self.config))
            .accept(tcp)
            .into_fallible();
        let mut tls = match accept.await {
            Ok(tls) => tls,
            Err((refused, mut tcp)) => {
                // Sends the handshake's alert, which `tcp` holds as a write in flight.
                tcp.shutdown().await?;
                return Err(refused.into());
            }
        };
        let alpn = tls.get_ref().1.alpn_protocol().map(<[u8]>::to_vec);
        let service = service_fn(move |request: http::Request<Incoming>| {
            let edge = Rc::clone(&self);
            async move { Ok::<_, Infallible>(edge.forward(request).await) }
        });
        match alpn.as_deref() {
            // The handshake is the challenge's answer.
            Some(ACME_TLS) => Ok(tls.shutdown().await?),
            Some(b"h2") => {
                let builder = http2::Builder::new(Spawn);
                Ok(builder.serve_connection(TokioIo::new(tls), service).await?)
            }
            _ => Ok(http1::Builder::new()
                .serve_connection(TokioIo::new(tls), service)
                .await?),
        }
    }

    /// Hands `request` to the imported `wasi:http/handler`, its body streamed both ways, and
    /// returns its response, or the redirect to sign in that a `401` to a browser becomes.
    async fn forward(&self, request: http::Request<Incoming>) -> Response<Body> {
        let Some(request) = forward::forwarded(request) else {
            return answer(StatusCode::BAD_REQUEST);
        };
        let (url, page) = (request.uri().clone(), forward::page(request.headers()));
        let response = match handle(request).await {
            Ok(response) => response,
            Err(code) => {
                eprintln!("request to {url} failed: {code:?}");
                return answer(StatusCode::BAD_GATEWAY);
            }
        };
        let sign_in = self.sign_in.borrow().clone();
        if let Some(location) = forward::redirect(response.status(), page, &url, sign_in.as_deref())
        {
            let mut response = answer(StatusCode::SEE_OTHER);
            response.headers_mut().insert(header::LOCATION, location);
            return response;
        }
        response.map(|body| body.map_err(|code| format!("{code:?}")).boxed_unsync())
    }
}

/// Sends `request` through the imported `wasi:http/handler`.
async fn handle(
    request: http::Request<Incoming>,
) -> Result<Response<IncomingResponseBody>, ErrorCode> {
    let request = http_into_wasi_request(request)?;
    http_from_wasi_response(handler::handle(request).await?)
}

/// Reads `tcp` as far as its ClientHello, puts the bytes read back, and returns the name the
/// ClientHello states, in lowercase.
///
/// # Errors
///
/// Returns [`Error::Io`] where the connection fails or ends first, and [`Error::Hello`] or
/// [`Error::TooLarge`] where what it sends is no ClientHello rustls takes.
async fn hello(tcp: &mut Tcp) -> Result<Option<String>, Error> {
    let (mut acceptor, mut read, mut chunk) = (Acceptor::default(), Vec::new(), [0; 4096]);
    let accepted = loop {
        let length = tcp.read(&mut chunk).await?;
        if length == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
        }
        read.extend_from_slice(&chunk[..length]);
        let mut rest = &chunk[..length];
        while !rest.is_empty() {
            if acceptor.read_tls(&mut rest)? == 0 {
                return Err(Error::TooLarge);
            }
        }
        match acceptor.accept() {
            Ok(Some(accepted)) => break accepted,
            Ok(None) => {}
            Err((refused, _)) => return Err(Error::Hello(refused)),
        }
    };
    tcp.unread(&read);
    Ok(accepted
        .client_hello()
        .server_name()
        .map(str::to_ascii_lowercase))
}

/// Splices `client` to `address`, both ways, untouched.
async fn splice(mut client: Tcp, address: SocketAddr) -> Result<(), Error> {
    let mut upstream = Tcp::connect(address)
        .await
        .map_err(|source| Error::Unreachable { address, source })?;
    tokio::io::copy_bidirectional(&mut client, &mut upstream).await?;
    Ok(())
}

/// Serves a connection to the HTTP port: redirects each request to its `https` URL.
async fn http(tcp: Tcp) -> Result<(), Error> {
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
