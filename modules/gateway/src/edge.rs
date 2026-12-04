//! [`Edge`]: each connection to a port of the edge, routed by [`Config::route`] and forwarded
//! over the unit's endpoint.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use client::control::Topology;
use client::control::admission::Admission;
use client::identity::{EndpointId, Report};
use client::{Client, net};
use http::header::{self, HeaderName, HeaderValue};
use http::uri::{PathAndQuery, Uri};
use http::{Request, Response, StatusCode, Version};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt as _, Full};
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};
use iroh_util::connection_pool::{self, ConnectionPool};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tracing::{debug, warn};

use crate::config::Route;
use crate::tls::{self, Configs};
use crate::{Backend, Config, DnsName, HTTP, TCP, Tcp, tcp};

/// The pause after a failed accept, as in axum's `serve`: the error is most often a full table of
/// file descriptors, which a pause lets drain.
const ACCEPT_ERROR: Duration = Duration::from_secs(1);

/// The headers of one connection, which a proxy does not forward (RFC 9110, 7.6.1).
const HOP_BY_HOP: [HeaderName; 6] = [
    header::CONNECTION,
    HeaderName::from_static("keep-alive"),
    HeaderName::from_static("proxy-connection"),
    header::TE,
    header::TRANSFER_ENCODING,
    header::UPGRADE,
];

/// The path of iroh's captive portal check, on port 80 of its relay's name.
const PORTAL: &str = "/generate_204";

/// The header of iroh's captive portal challenge.
const CHALLENGE: HeaderName = HeaderName::from_static("x-iroh-challenge");

/// The header of the answer to iroh's captive portal challenge.
const RESPONSE: HeaderName = HeaderName::from_static("x-iroh-response");

/// An error of a body or an exchange the edge forwards: its source's.
type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// A body as the edge streams it.
type Body = UnsyncBoxBody<Bytes, BoxError>;

/// The edge on its ports. Clones share it.
#[derive(Debug, Clone)]
pub(crate) struct Edge(Arc<Shared>);

/// What each of the edge's connections reads.
#[derive(Debug)]
struct Shared {
    config: Arc<Config>,
    certificates: Configs,
    relay: Option<u16>,
    connected: watch::Receiver<Option<Arc<Connected>>>,
}

/// The edge's place in the locket once its unit's client has connected: the topology its
/// backends resolve in, the admission the relay asks, and a pool of connections of each protocol
/// it forwards on.
#[derive(Debug)]
pub(crate) struct Connected {
    topology: watch::Receiver<Topology>,
    admission: watch::Receiver<Admission>,
    http: ConnectionPool,
    tcp: ConnectionPool,
}

impl Connected {
    /// Returns the place of `client`.
    pub(crate) fn new(client: &Client) -> Connected {
        let endpoint = client.endpoint().get_ref();
        let mut options = connection_pool::Options::default();
        options.connect_timeout = net::ANSWER;
        Connected {
            topology: client.topology(),
            admission: client.admission(),
            http: ConnectionPool::new(endpoint.clone(), HTTP.as_bytes(), options.clone()),
            tcp: ConnectionPool::new(endpoint.clone(), TCP.as_bytes(), options),
        }
    }

    /// Returns whether `endpoint`, carrying `token`, may connect to the locket's relay
    /// ([`Admission::relays`]).
    pub(crate) fn relays(&self, endpoint: &EndpointId, token: Option<&str>) -> bool {
        self.admission.borrow().relays(endpoint, token)
    }

    /// Returns the endpoint of `backend` in the newest topology, or `None` while it declares no
    /// such unit.
    fn resolve(&self, backend: &Backend) -> Option<EndpointId> {
        backend.resolve(&self.topology.borrow())
    }
}

impl Edge {
    /// Returns the edge of `config`, terminating TLS by `certificates`, passing the relay's
    /// connections to `relay`, its HTTPS port on 127.0.0.1, and reaching the locket once
    /// `connected` holds the unit's place in it.
    pub(crate) fn new(
        config: Arc<Config>,
        certificates: Configs,
        relay: Option<u16>,
        connected: watch::Receiver<Option<Arc<Connected>>>,
    ) -> Edge {
        Edge(Arc::new(Shared {
            config,
            certificates,
            relay,
            connected,
        }))
    }

    /// Returns the unit's place in the locket, or `None` while its client connects.
    fn connected(&self) -> Option<Arc<Connected>> {
        self.0.connected.borrow().clone()
    }

    /// Accepts each connection of `listener`, bound to `port`, serving it on its own task; a
    /// failed accept is retried after a pause.
    pub(crate) async fn listen(self, port: u16, listener: TcpListener) {
        loop {
            match listener.accept().await {
                Ok((tcp, client)) => {
                    let client = SocketAddr::new(client.ip().to_canonical(), client.port());
                    tokio::spawn(self.clone().connection(port, tcp, client));
                }
                Err(error) => {
                    warn!(port, error = %Report::new(&error), "failed to accept connection");
                    tokio::time::sleep(ACCEPT_ERROR).await;
                }
            }
        }
    }

    /// Serves `tcp`, from `client` to `port`, by its route: its ClientHello's name read first
    /// where the port's routing needs it.
    async fn connection(self, port: u16, tcp: TcpStream, client: SocketAddr) {
        let edge = match tcp.local_addr() {
            Ok(local) => SocketAddr::new(local.ip().to_canonical(), port),
            Err(error) => return debug!(%client, error = %Report::new(&error), "connection ended"),
        };
        let (name, stream) = if self.0.config.named(port) {
            match tls::hello(tcp).await {
                Ok(hello) => hello,
                Err(error) => {
                    return debug!(%client, port, error = %Report::new(&error), "no ClientHello");
                }
            }
        } else {
            (None, tls::unread(tcp))
        };
        match self.0.config.route(port, name.as_deref()) {
            Some(Route::Redirect) => self.redirect(stream).await,
            Some(Route::Https(name)) => {
                let name = name.clone();
                self.https(stream, name, client).await;
            }
            Some(Route::Tcp(ingress)) => self.forward(stream, client, edge, ingress).await,
            Some(Route::Relay) => self.relay(stream, client).await,
            None => debug!(%client, port, ?name, "no ingress at this name"),
        }
    }

    /// Forwards `stream`, from `client` to `edge`, to `ingress` behind its PROXY header: to its
    /// loopback port for this host's own, else over a new stream of [`TCP`] to its forwarder.
    async fn forward<S>(&self, stream: S, client: SocketAddr, edge: SocketAddr, ingress: &Tcp)
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let header = tcp::header(client, edge, ingress.name.as_str());
        let forwarded = async {
            let Some(forwarder) = &ingress.forwarder else {
                let local = tcp::deliver(ingress.local, &header).await?;
                tcp::splice(stream, local).await;
                return Ok(());
            };
            let connected = self.connected().ok_or("unit `gateway` not connected")?;
            let peer = connected
                .resolve(forwarder)
                .ok_or("forwarder not declared")?;
            let connection = connected.tcp.get_or_connect(peer).await?;
            let (mut send, receive) = connection.open_bi().await?;
            send.write_all(&header).await?;
            // The pool keeps the connection while its reference lives: until the splice ends.
            tcp::splice(stream, tokio::io::join(receive, send)).await;
            Ok::<_, BoxError>(())
        };
        if let Err(error) = forwarded.await {
            let error = Report::new(error.as_ref());
            warn!(name = %ingress.name, %error, "failed to forward connection");
        }
    }

    /// Passes `stream`, from `client`, untouched to the relay's HTTPS port on 127.0.0.1.
    async fn relay(&self, stream: tls::Replayed, client: SocketAddr) {
        let Some(port) = self.0.relay else {
            return warn!(%client, "no relay");
        };
        match tcp::deliver(port, &[]).await {
            Ok(relay) => tcp::splice(stream, relay).await,
            Err(error) => warn!(%client, error = %Report::new(&error), "failed to reach relay"),
        }
    }

    /// Answers each request of `stream` with `308` to its `https` URL, for a name the edge takes
    /// HTTPS for; `GET /generate_204` for the relay's name with iroh's captive portal answer; and
    /// `404` otherwise.
    async fn redirect(self, stream: tls::Replayed) {
        let service = hyper::service::service_fn(move |request: Request<Incoming>| {
            let relay = self
                .0
                .config
                .relay
                .as_ref()
                .map(|relay| relay.name.as_str());
            if relay.is_some() && host(&request) == relay && request.uri().path() == PORTAL {
                return std::future::ready(Ok::<_, Infallible>(portal(&request)));
            }
            let name = host(&request).filter(|name| self.0.config.http.contains_key(*name));
            let response = match name {
                Some(name) => {
                    let path = request.uri().path_and_query();
                    let path = path.map_or("/", PathAndQuery::as_str);
                    let mut response = answer(StatusCode::PERMANENT_REDIRECT, String::new());
                    let location = HeaderValue::try_from(format!("https://{name}{path}"));
                    let location = location.expect("a name and a path make a header value");
                    response.headers_mut().insert(header::LOCATION, location);
                    response
                }
                None => answer(StatusCode::NOT_FOUND, "no ingress at this name".to_owned()),
            };
            std::future::ready(Ok::<_, Infallible>(response))
        });
        let served = hyper::server::conn::http1::Builder::new()
            .serve_connection(TokioIo::new(stream), service)
            .await;
        if let Err(error) = served {
            debug!(error = %Report::new(&error), "connection on port 80 ended");
        }
    }

    /// Completes the TLS handshake of `stream`, for `name`, and forwards each of its requests,
    /// from `client`.
    async fn https(self, stream: tls::Replayed, name: DnsName, client: SocketAddr) {
        let Some(config) = self.0.certificates.get(&name) else {
            return warn!(%name, "no certificate");
        };
        let config = Arc::clone(config);
        let tls = match tls::accept(config, stream).await {
            Ok(Some(tls)) => tls,
            Ok(None) => return,
            Err(error) => {
                return debug!(%client, error = %Report::new(&error), "failed TLS handshake");
            }
        };
        let service = hyper::service::service_fn(move |request: Request<Incoming>| {
            let (edge, name) = (self.clone(), name.clone());
            async move { Ok::<_, Infallible>(edge.request(&name, request, client).await) }
        });
        let served = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new())
            .serve_connection(TokioIo::new(tls), service)
            .await;
        if let Err(error) = served {
            debug!(%client, error = %Report::new(error.as_ref()), "connection on port 443 ended");
        }
    }

    /// Forwards `request`, which `client` sent over a connection to `name`, to the unit of
    /// `name`'s ingress: `421` for a request naming another name, `502` when the unit is not
    /// declared or does not answer.
    async fn request(
        &self,
        name: &DnsName,
        request: Request<Incoming>,
        client: SocketAddr,
    ) -> Response<Body> {
        if host(&request).is_some_and(|host| !host.eq_ignore_ascii_case(name.as_str())) {
            let refused = format!("connection is to `{name}`");
            return answer(StatusCode::MISDIRECTED_REQUEST, refused);
        }
        let backend = &self.0.config.http[name];
        let Some(connected) = self.connected() else {
            let refused = "unit `gateway` not connected".to_owned();
            return answer(StatusCode::SERVICE_UNAVAILABLE, refused);
        };
        let Some(unit) = connected.resolve(backend) else {
            return answer(StatusCode::BAD_GATEWAY, format!("{backend} not declared"));
        };
        match send(&connected, unit, forwarded(request, name, client)).await {
            Ok(response) => {
                let mut response = response.map(boxed);
                strip(response.headers_mut());
                response
            }
            Err(error) => {
                let error = Report::new(error.as_ref());
                warn!(%name, %backend, %error, "failed to forward request");
                answer(StatusCode::BAD_GATEWAY, format!("no answer from {backend}"))
            }
        }
    }
}

/// Sends `request` to `unit` over a new stream of [`HTTP`] on `connected`'s pooled connection.
async fn send(
    connected: &Connected,
    unit: EndpointId,
    request: Request<Incoming>,
) -> Result<Response<Incoming>, BoxError> {
    let connection = connected.http.get_or_connect(unit).await?;
    let (send, receive) = connection.open_bi().await?;
    let stream = TokioIo::new(tokio::io::join(receive, send));
    let (mut sender, exchange) = hyper::client::conn::http1::handshake(stream).await?;
    tokio::spawn(async move {
        // The pool keeps the connection while this reference lives: until the exchange ends.
        let _connection = connection;
        if let Err(error) = exchange.await {
            debug!(%unit, error = %Report::new(&error), "stream of {HTTP} ended");
        }
    });
    Ok(sender.send_request(request.map(boxed)).await?)
}

/// Returns the name `request` is for, without a port: its URI's host when the request target is
/// in absolute form, as HTTP/2's `:authority` is, and else its `Host` header's.
fn host<B>(request: &Request<B>) -> Option<&str> {
    request.uri().host().or_else(|| {
        let host = request.headers().get(header::HOST)?.to_str().ok()?;
        host.split(':').next()
    })
}

/// Returns `request` as the unit is handed it: HTTP/1.1 to its path at `Host: <name>`, without
/// the headers of the client's connection, and naming the client in `Forwarded` (RFC 7239).
fn forwarded(
    mut request: Request<Incoming>,
    name: &DnsName,
    client: SocketAddr,
) -> Request<Incoming> {
    let path = request.uri().path_and_query().cloned();
    *request.uri_mut() = Uri::from(path.unwrap_or_else(|| PathAndQuery::from_static("/")));
    *request.version_mut() = Version::HTTP_11;
    let headers = request.headers_mut();
    strip(headers);
    let host = HeaderValue::try_from(name.as_str()).expect("a DNS name is a header value");
    headers.insert(header::HOST, host);
    let forwarded = format!("for=\"{client}\";host={name};proto=https");
    let forwarded =
        HeaderValue::try_from(forwarded).expect("an address and a name make a header value");
    headers.insert(header::FORWARDED, forwarded);
    request
}

/// Removes the hop-by-hop headers from `headers`: those [`HOP_BY_HOP`] lists and those
/// `Connection` names.
fn strip(headers: &mut http::HeaderMap) {
    let named: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| HeaderName::try_from(name.trim()).ok())
        .collect();
    for name in HOP_BY_HOP.iter().chain(&named) {
        headers.remove(name);
    }
}

/// Returns `body` as a [`Body`].
fn boxed<B>(body: B) -> Body
where
    B: http_body_util::BodyExt<Data = Bytes> + Send + 'static,
    B::Error: Into<BoxError>,
{
    body.map_err(Into::into).boxed_unsync()
}

/// Returns iroh's captive portal answer to `request`: `204`, with its `X-Iroh-Challenge` echoed
/// as `X-Iroh-Response: response <challenge>` where the challenge is of iroh's form.
fn portal<B>(request: &Request<B>) -> Response<Body> {
    let mut response = answer(StatusCode::NO_CONTENT, String::new());
    let challenge = request
        .headers()
        .get(CHALLENGE)
        .and_then(|value| value.to_str().ok());
    let challenge = challenge.filter(|challenge| {
        let character = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
        !challenge.is_empty() && challenge.len() < 64 && challenge.chars().all(character)
    });
    if let Some(challenge) = challenge {
        let value = HeaderValue::try_from(format!("response {challenge}"));
        let value = value.expect("a challenge of iroh's form makes a header value");
        response.headers_mut().insert(RESPONSE, value);
    }
    response
}

/// Returns a response of `status` whose body is `text`.
fn answer(status: StatusCode, text: String) -> Response<Body> {
    let body = Full::new(Bytes::from(text)).map_err(|never: Infallible| match never {});
    let mut response = Response::new(body.boxed_unsync());
    *response.status_mut() = status;
    response
}
