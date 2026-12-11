//! The listeners, on every address of both families: the HTTPS port, the HTTP port, and each
//! public port the routes hold ([`Routes`]). A connection goes where its port's routes send it:
//! terminated, its TLS served as HTTP/1.1 or HTTP/2 by the ALPN negotiated and each request
//! handed to the imported `wasi:http/handler`; passed untouched to the relay; carried to a
//! module's port of this host behind a PROXY header; or carried to another host by `CONNECT`.
//! A ClientHello that offers `acme-tls/1` for a name this edge holds a certificate of is
//! answered here. The HTTP port redirects each request to HTTPS.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::rc::Rc;
use std::sync::Arc;

use bytes::Bytes;
use futures::channel::mpsc::UnboundedSender;
use futures::future::{AbortHandle, Abortable};
use http::{Response, StatusCode, header};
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
use tokio_rustls::TlsAcceptor;
use wasip3::http::types::ErrorCode;
use wasip3::http_compat::{IncomingResponseBody, http_from_wasi_response, http_into_wasi_request};

use crate::Error;
use crate::bindings::wasi::http::handler;
use crate::routes::{Dispatch, Routes, Target};
use crate::tls::ACME_TLS;
use crate::{connect, forward, proxy};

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
    /// The listeners of each port, one of each family, by the port.
    listening: RefCell<BTreeMap<u16, Vec<AbortHandle>>>,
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
            ended,
        }
    }

    /// Serves `routes`: listens on the HTTP port and each port they hold, on every address of
    /// both families, and stops listening on each port they no longer hold.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Listen`] for the first port that cannot be listened on.
    pub(crate) fn route(self: &Rc<Self>, routes: Routes) -> Result<(), Error> {
        let mut wanted = routes.ports();
        wanted.insert(self.ports.http);
        *self.routes.borrow_mut() = Rc::new(routes);
        let mut listening = self.listening.borrow_mut();
        listening.retain(|port, handles| {
            let kept = wanted.contains(port);
            if !kept {
                handles.iter().for_each(AbortHandle::abort);
            }
            kept
        });
        for port in wanted {
            if listening.contains_key(&port) {
                continue;
            }
            let mut handles = Vec::new();
            for ip in [Ipv4Addr::UNSPECIFIED.into(), Ipv6Addr::UNSPECIFIED.into()] {
                let listener = Listener::bind(SocketAddr::new(ip, port));
                let listener = match listener {
                    Ok(listener) => listener,
                    Err(source) => {
                        handles.iter().for_each(AbortHandle::abort);
                        return Err(Error::Listen { port, source });
                    }
                };
                let (handle, registration) = AbortHandle::new_pair();
                let accepting = Rc::clone(self).accept(listener, port);
                let edge = Rc::clone(self);
                wit_bindgen::spawn_local(async move {
                    if let Ok(ended) = Abortable::new(accepting, registration).await {
                        drop(edge.ended.unbounded_send(ended));
                    }
                });
                handles.push(handle);
            }
            listening.insert(port, handles);
        }
        Ok(())
    }

    /// Serves each connection `listener` accepts on `port`, each as a task of its own, until the
    /// listener ends.
    async fn accept(self: Rc<Self>, mut listener: Listener, port: u16) -> Error {
        while let Some(tcp) = listener.accept().await {
            let edge = Rc::clone(&self);
            wit_bindgen::spawn_local(async move {
                if let Err(error) = edge.serve(tcp, port).await {
                    eprintln!(
                        "connection on port {port} ended: {}",
                        locket::schema::Report::new(&error)
                    );
                }
            });
        }
        Error::Connection(format!("listener on port {port} ended").into())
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
        let hello = hello(&mut tcp).await?;
        let target = hello.name.as_ref().and_then(|name| named.get(name));
        match target {
            Some(Target::Terminated) => self.terminate(tcp).await,
            Some(Target::Relay(_)) if hello.challenge => self.terminate(tcp).await,
            Some(target) => carry(tcp, target).await,
            // A name the port does not serve is refused: in the handshake on the HTTPS port.
            None if port == self.ports.https => self.terminate(tcp).await,
            None => Ok(()),
        }
    }

    /// Terminates the TLS of `tcp` and serves its requests, or answers the TLS-ALPN-01
    /// challenge its handshake asks for.
    async fn terminate(self: Rc<Self>, tcp: Tcp) -> Result<(), Error> {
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
        let service = service_fn(move |request: http::Request<Incoming>| async move {
            Ok::<_, Infallible>(forward(request).await)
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
}

/// Carries `tcp` to `target`: untouched to the relay, behind a PROXY header to a module's port
/// of this host, or by `CONNECT` to another host.
async fn carry(tcp: Tcp, target: &Target) -> Result<(), Error> {
    let (peer, reached) = (tcp.peer(), tcp.local());
    let addresses = || -> Result<(SocketAddr, SocketAddr), Error> {
        let failed = |error: wasip3::sockets::types::ErrorCode| io::Error::other(error.to_string());
        Ok((peer.map_err(failed)?, reached.map_err(failed)?))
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
/// returns its response.
async fn forward(request: http::Request<Incoming>) -> Response<Body> {
    let Some(request) = forward::forwarded(request) else {
        return answer(StatusCode::BAD_REQUEST);
    };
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
/// Returns [`Error::Connection`] where the connection fails or ends first, or what it sends is no
/// ClientHello rustls takes.
async fn hello(tcp: &mut Tcp) -> Result<Hello, Error> {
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
                return Err(Error::Connection("ClientHello too large".into()));
            }
        }
        match acceptor.accept() {
            Ok(Some(accepted)) => break accepted,
            Ok(None) => {}
            Err((refused, _)) => return Err(Error::Connection(Box::new(refused))),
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
async fn splice(mut client: Tcp, address: SocketAddr, header: &[u8]) -> Result<(), Error> {
    let mut upstream = Tcp::connect(address)
        .await
        .map_err(|source| Error::Connection(format!("{address} unreachable: {source}").into()))?;
    upstream.write_all(header).await?;
    upstream.flush().await?;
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
