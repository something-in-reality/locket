//! The listeners, on every address of both families: the HTTPS port, the HTTP port, and each
//! public port the routes hold ([`Routes`]). A connection goes where its port's routes send it:
//! terminated, its TLS served as HTTP/1.1 or HTTP/2 by the ALPN negotiated and each request
//! handed to the imported `wasi:http/handler`; passed untouched to the relay; carried to a
//! module's port of this host behind a PROXY header; or carried to another host by `CONNECT`.
//! A ClientHello that offers `acme-tls/1` for a name this edge holds a certificate of is
//! answered here. The HTTP port redirects each request to HTTPS.
//!
//! A port another socket holds is listened on again after a wait, by `locket::retry`. The edge
//! holds at most [`CONNECTIONS`] connections, and accepts the next once one ends. A connection
//! read as far as its ClientHello or terminated has [`HANDSHAKE`] to complete its handshake;
//! once terminated, HTTP/1.1 has [`IDLE`] to send each request's head, the first and each after,
//! and HTTP/2 is closed where it does not answer a ping sent after [`IDLE`] without a frame.
//! A request terminated is handed on only for a name the edge terminates, and never as
//! `CONNECT`: a connection is carried to a module's port by [`carry`] alone.
//!
//! A connection that fails by the edge or its upstream writes one line to standard error
//! ([`Error::Connection`]); one that ends by what its client did writes none ([`Error::Client`]).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::pin;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::channel::mpsc::UnboundedSender;
use futures::future::{AbortHandle, Abortable};
use http::{Method, Response, StatusCode, header};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt as _, Empty};
use hyper::body::Incoming;
use hyper::server::conn::{http1, http2};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use locket::tcp::{Listener, Tcp};
use rustls::ServerConfig;
use rustls::server::Acceptor;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::Semaphore;
use tokio_rustls::TlsAcceptor;
use wasip3::http::types::ErrorCode;
use wasip3::http_compat::{IncomingResponseBody, http_from_wasi_response, http_into_wasi_request};

use crate::Error;
use crate::bindings::wasi::http::handler;
use crate::routes::{Dispatch, Routes, Target};
use crate::timer::{Clock, within};
use crate::tls::ACME_TLS;
use crate::{connect, forward, proxy};

/// The most connections the edge holds at once. Its memory, 256 MiB, holds a TLS session and
/// HTTP/1.1's buffer of [`BUFFER`] for each; HTTP/2 buffers [`BUFFER`] of each response a client
/// is slow to read, and what hyper's windows admit of its requests.
const CONNECTIONS: usize = 1024;

/// The most an HTTP/1.1 connection buffers of a request: its head, and what is read ahead.
const BUFFER: usize = 64 * 1024;

/// How long a connection has to complete its TLS handshake, its ClientHello read first.
const HANDSHAKE: Duration = Duration::from_secs(10);

/// How long an HTTP/1.1 connection has to send each request's head, and how long HTTP/2 may be
/// without a frame before it is pinged.
const IDLE: Duration = Duration::from_secs(30);

/// The body of a response `reverse-proxy` sends.
type Body = UnsyncBoxBody<Bytes, String>;

/// The ports of the edge's own: HTTPS, and HTTP, which redirects to HTTPS.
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
    ports: Ports,
    routes: RefCell<Rc<Routes>>,
    /// The listening of each port, on both families, by the port.
    listening: RefCell<BTreeMap<u16, AbortHandle>>,
    /// A permit of each connection held, of [`CONNECTIONS`].
    held: Arc<Semaphore>,
    /// Takes why a listener ended.
    ended: UnboundedSender<Error>,
}

impl Edge {
    /// Returns the edge on `ports` that terminates TLS by `config`, and tells `ended` why a
    /// listener ended.
    pub(crate) fn new(
        config: Arc<ServerConfig>,
        ports: Ports,
        ended: UnboundedSender<Error>,
    ) -> Edge {
        Edge {
            config,
            ports,
            routes: RefCell::new(Rc::new(Routes::default())),
            listening: RefCell::new(BTreeMap::new()),
            held: Arc::new(Semaphore::new(CONNECTIONS)),
            ended,
        }
    }

    /// Serves `routes`: listens on the HTTP port and each port they hold, on every address of
    /// both families, and stops listening on each port they no longer hold.
    pub(crate) fn route(self: &Rc<Self>, routes: Routes) {
        let mut wanted = routes.ports();
        wanted.insert(self.ports.http);
        *self.routes.borrow_mut() = Rc::new(routes);
        let mut listening = self.listening.borrow_mut();
        listening.retain(|port, handle| {
            let kept = wanted.contains(port);
            if !kept {
                handle.abort();
            }
            kept
        });
        for port in wanted {
            if listening.contains_key(&port) {
                continue;
            }
            let (handle, registration) = AbortHandle::new_pair();
            let edge = Rc::clone(self);
            wit_bindgen::spawn_local(async move {
                let listened = Abortable::new(Rc::clone(&edge).listen(port), registration);
                if let Ok(ended) = listened.await {
                    drop(edge.ended.unbounded_send(ended));
                }
            });
            listening.insert(port, handle);
        }
    }

    /// Listens on `port` on every address of both families, again after a wait while another
    /// socket holds it, and serves each connection accepted until a listener ends; returns why.
    async fn listen(self: Rc<Self>, port: u16) -> Error {
        let what = format!("listening on port {port}");
        let bound = locket::retry(&what, Error::is_transient, || {
            std::future::ready(bind(port))
        });
        let [v4, v6] = match bound.await {
            Ok(listeners) => listeners,
            Err(error) => return error,
        };
        let v4 = pin!(Rc::clone(&self).accept(v4, port));
        let v6 = pin!(self.accept(v6, port));
        futures::future::select(v4, v6).await.factor_first().0
    }

    /// Serves each connection `listener` accepts on `port`, each as a task of its own, once the
    /// edge holds fewer than [`CONNECTIONS`], until the listener ends.
    async fn accept(self: Rc<Self>, mut listener: Listener, port: u16) -> Error {
        loop {
            let held = Arc::clone(&self.held).acquire_owned().await;
            let held = held.expect("the edge's semaphore is never closed");
            let Some(tcp) = listener.accept().await else {
                break;
            };
            let edge = Rc::clone(&self);
            wit_bindgen::spawn_local(async move {
                match edge.serve(tcp, port).await {
                    Ok(()) | Err(Error::Client(_)) => {}
                    Err(error) => eprintln!(
                        "connection on port {port} failed: {}",
                        locket::schema::Report::new(&error)
                    ),
                }
                drop(held);
            });
        }
        Error::connection(format!("listener on port {port} ended"))
    }

    /// Serves `tcp`, a connection to `port`, where the routes send it.
    async fn serve(self: Rc<Self>, mut tcp: Tcp, port: u16) -> Result<(), Error> {
        if port == self.ports.http {
            return http(tcp).await;
        }
        let routes = Rc::clone(&self.routes.borrow());
        let named = match routes.dispatch(port) {
            None => return Ok(()),
            Some(Dispatch::One(target)) => return carry(tcp, target).await,
            Some(Dispatch::Named(named)) => named,
        };
        let hello = within(HANDSHAKE, hello(&mut tcp))
            .await
            .map_err(Error::client)??;
        let target = hello.name.as_ref().and_then(|name| named.get(name));
        match target {
            Some(Target::Terminated) => self.terminate(tcp, routes).await,
            Some(Target::Relay(_)) if hello.challenge => self.terminate(tcp, routes).await,
            Some(target) => carry(tcp, target).await,
            // A name the port does not serve is refused: in the handshake on the HTTPS port.
            None if port == self.ports.https => self.terminate(tcp, routes).await,
            None => Ok(()),
        }
    }

    /// Terminates the TLS of `tcp` and serves its requests for the names `routes` terminates, or
    /// answers the TLS-ALPN-01 challenge its handshake asks for.
    async fn terminate(self: Rc<Self>, tcp: Tcp, routes: Rc<Routes>) -> Result<(), Error> {
        let accept = TlsAcceptor::from(Arc::clone(&self.config))
            .accept(tcp)
            .into_fallible();
        let mut tls = match within(HANDSHAKE, accept).await.map_err(Error::client)? {
            Ok(tls) => tls,
            Err((error, mut tcp)) => {
                // Sends the handshake's alert, which `tcp` holds as a write in flight; the refusal
                // ends the connection however the alert goes.
                drop(tcp.shutdown().await);
                return Err(refused(error));
            }
        };
        let alpn = tls.get_ref().1.alpn_protocol().map(<[u8]>::to_vec);
        let service = service_fn(move |request: http::Request<Incoming>| {
            let routes = Rc::clone(&routes);
            async move { Ok::<_, Infallible>(forward(request, &routes).await) }
        });
        match alpn.as_deref() {
            // The handshake is the challenge's answer, however the connection closes after it.
            Some(ACME_TLS) => {
                drop(tls.shutdown().await);
                Ok(())
            }
            Some(b"h2") => {
                let mut builder = http2::Builder::new(Spawn);
                builder.timer(Clock).keep_alive_interval(IDLE);
                builder.max_send_buf_size(BUFFER);
                let connection = builder.serve_connection(TokioIo::new(tls), service);
                connection.await.map_err(served)
            }
            _ => {
                let connection = http1().serve_connection(TokioIo::new(tls), service);
                connection.await.map_err(served)
            }
        }
    }
}

/// Carries `tcp` to `target`: untouched to the relay, behind a PROXY header to a module's port
/// of this host, or by `CONNECT` to another host.
async fn carry(tcp: Tcp, target: &Target) -> Result<(), Error> {
    let (peer, reached) = (tcp.peer(), tcp.local());
    let addresses = || -> Result<(SocketAddr, SocketAddr), Error> {
        Ok((
            peer.map_err(Error::client)?,
            reached.map_err(Error::client)?,
        ))
    };
    match target {
        Target::Terminated => Ok(()),
        Target::Relay(address) => splice(tcp, *address, &[]).await,
        Target::Local { name, port } => {
            let (peer, reached) = addresses()?;
            let header = proxy::header(peer, reached, name)?;
            let address = SocketAddr::from((Ipv4Addr::LOCALHOST, *port));
            splice(tcp, address, &header).await
        }
        Target::Remote { name, port } => {
            let (peer, reached) = addresses()?;
            connect::carry(tcp, name, *port, peer, reached).await
        }
    }
}

/// Hands `request` to the imported `wasi:http/handler`, its body streamed both ways, and
/// returns its response: `405` for `CONNECT`, and `421` for a name `routes` does not terminate.
async fn forward(request: http::Request<Incoming>, routes: &Routes) -> Response<Body> {
    if request.method() == Method::CONNECT {
        return answer(StatusCode::METHOD_NOT_ALLOWED);
    }
    let Some(request) = forward::forwarded(request) else {
        return answer(StatusCode::BAD_REQUEST);
    };
    if !(request.uri().host()).is_some_and(|name| routes.terminates(name)) {
        return answer(StatusCode::MISDIRECTED_REQUEST);
    }
    let url = request.uri().clone();
    let response = match handle(request).await {
        Ok(response) => response,
        Err(code) => {
            eprintln!("request to {url} failed: {code:?}");
            return answer(StatusCode::BAD_GATEWAY);
        }
    };
    response.map(|body| body.map_err(|code| format!("{code:?}")).boxed_unsync())
}

/// Sends `request` through the imported `wasi:http/handler`.
async fn handle(
    request: http::Request<Incoming>,
) -> Result<Response<IncomingResponseBody>, ErrorCode> {
    let request = http_into_wasi_request(request)?;
    http_from_wasi_response(handler::handle(request).await?)
}

/// What a ClientHello states: its name, in lowercase, and whether it offers `acme-tls/1`.
struct Hello {
    name: Option<String>,
    challenge: bool,
}

/// Reads `tcp` as far as its ClientHello, puts the bytes read back, and returns what it states.
///
/// # Errors
///
/// Returns [`Error::Client`] where the connection fails or ends first, or what it sends is no
/// ClientHello rustls takes.
async fn hello(tcp: &mut Tcp) -> Result<Hello, Error> {
    let (mut acceptor, mut read, mut chunk) = (Acceptor::default(), Vec::new(), [0; 4096]);
    let accepted = loop {
        let length = tcp.read(&mut chunk).await.map_err(Error::client)?;
        if length == 0 {
            return Err(Error::client(io::Error::from(io::ErrorKind::UnexpectedEof)));
        }
        read.extend_from_slice(&chunk[..length]);
        let mut rest = &chunk[..length];
        while !rest.is_empty() {
            if acceptor.read_tls(&mut rest).map_err(Error::client)? == 0 {
                return Err(Error::client("ClientHello too large"));
            }
        }
        match acceptor.accept() {
            Ok(Some(accepted)) => break accepted,
            Ok(None) => {}
            Err((refused, _)) => return Err(Error::client(refused)),
        }
    };
    tcp.unread(&read);
    let hello = accepted.client_hello();
    Ok(Hello {
        name: hello.server_name().map(str::to_ascii_lowercase),
        challenge: hello
            .alpn()
            .is_some_and(|mut offered| offered.any(|protocol| protocol == ACME_TLS)),
    })
}

/// Splices `client` to `address`, both ways, after sending `header` to it.
///
/// # Errors
///
/// Returns [`Error::Connection`] where `address` is unreachable or does not take `header`, and
/// [`Error::Client`] where either end fails once both are connected: what a client sends can end
/// the module's end as it ends its own.
async fn splice(mut client: Tcp, address: SocketAddr, header: &[u8]) -> Result<(), Error> {
    let unreachable = |source| Error::connection(format!("{address} unreachable: {source}"));
    let mut upstream = Tcp::connect(address).await.map_err(unreachable)?;
    let sent = async {
        upstream.write_all(header).await?;
        upstream.flush().await
    };
    sent.await.map_err(Error::connection)?;
    let spliced = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    spliced.map_err(Error::client)?;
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
    let connection = http1().serve_connection(TokioIo::new(tcp), service);
    connection.await.map_err(served)
}

/// Returns HTTP/1.1's server: each request's head within [`IDLE`], buffering at most
/// [`BUFFER`].
fn http1() -> http1::Builder {
    let mut builder = http1::Builder::new();
    builder
        .timer(Clock)
        .header_read_timeout(IDLE)
        .max_buf_size(BUFFER);
    builder
}

/// Listens on `port` on the unspecified address of each family.
///
/// # Errors
///
/// Returns [`Error::Listen`] where either cannot be listened on.
fn bind(port: u16) -> Result<[Listener; 2], Error> {
    let listen = |ip: std::net::IpAddr| {
        Listener::bind(SocketAddr::new(ip, port)).map_err(|source| Error::Listen { port, source })
    };
    Ok([
        listen(Ipv4Addr::UNSPECIFIED.into())?,
        listen(Ipv6Addr::UNSPECIFIED.into())?,
    ])
}

/// Returns the error of a TLS handshake tokio-rustls refused with `error`: [`Error::Connection`]
/// where rustls failed with [`rustls::Error::Other`], as the edge's signer
/// ([`Named`](crate::key::Named)) and its crypto provider fail, and [`Error::Client`] otherwise.
fn refused(error: io::Error) -> Error {
    let cause = error.get_ref().and_then(|cause| cause.downcast_ref());
    if matches!(cause, Some(rustls::Error::Other(_))) {
        Error::connection(error)
    } else {
        Error::client(error)
    }
}

/// Returns the error of a connection hyper served: [`Error::Connection`] where hyper classes it
/// its user's ([`hyper::Error::is_user`]), the handler's response body failing or ending short,
/// and [`Error::Client`] otherwise.
fn served(error: hyper::Error) -> Error {
    if error.is_user() {
        Error::connection(error)
    } else {
        Error::client(error)
    }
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

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;

    /// Returns tokio-rustls's error of a handshake rustls ended with `error`.
    fn handshake(error: rustls::Error) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, error)
    }

    #[test]
    fn a_handshake_the_edges_signer_fails_is_the_edges() {
        let unsigned = Error::Unedged;
        let other = rustls::Error::Other(rustls::OtherError(Arc::new(unsigned)));
        assert_matches!(refused(handshake(other)), Error::Connection(_));
    }

    #[test]
    fn a_handshake_a_client_ends_or_asks_no_name_served_of_is_the_clients() {
        let unserved = rustls::Error::General("no server certificate chain resolved".to_owned());
        let misbehaved = rustls::Error::PeerMisbehaved(rustls::PeerMisbehaved::MissingKeyShare);
        let reset = io::Error::from(io::ErrorKind::ConnectionReset);
        for error in [handshake(unserved), handshake(misbehaved), reset] {
            assert_matches!(refused(error), Error::Client(_));
        }
    }
}
