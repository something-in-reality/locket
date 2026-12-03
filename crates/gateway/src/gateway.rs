//! [`Gateway`]: ports 80 and 443 in, each request forwarded to a host that runs its app.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use app::Caller;
use http::header::{self, HeaderName, HeaderValue};
use http::uri::{PathAndQuery, Uri};
use http::{Request, Response, StatusCode, Version};
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};
use identity::{EndpointId, Host, Id, Report};
use iroh::Endpoint;
use iroh_util::connection_pool::{self, ConnectionPool};
use protocol::process;
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use tokio_rustls_acme::caches::DirCache;
use tokio_rustls_acme::AcmeConfig;
use tracing::{debug, warn};

use crate::error::Result;
use crate::origin::Origin;
use crate::tls::{self, Certificates};
use crate::{ALPN, Body, answer, boxed};

/// The pause after a failed accept, as in axum's `serve`: the error is most often a full table of
/// file descriptors, which a pause lets drain.
const ACCEPT_ERROR: Duration = Duration::from_secs(1);

/// The longest the gateway takes to reach a host that runs an app.
const CONNECT: Duration = Duration::from_secs(10);

/// The headers of one connection, which a proxy does not forward (RFC 9110, 7.6.1).
const HOP_BY_HOP: [HeaderName; 6] = [
    header::CONNECTION,
    HeaderName::from_static("keep-alive"),
    HeaderName::from_static("proxy-connection"),
    header::TE,
    header::TRANSFER_ENCODING,
    header::UPGRADE,
];

/// The locket's public edge on its host: HTTPS for each app's domain, forwarded over iroh to the
/// first host of the app that answers.
pub struct Gateway {
    edge: Edge,
    acme: Vec<tls::Acme>,
}

impl fmt::Debug for Gateway {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Gateway")
            .field("edge", &self.edge)
            .finish_non_exhaustive()
    }
}

/// What each of the gateway's connections reads.
#[derive(Debug, Clone)]
struct Edge {
    endpoint: Endpoint,
    routes: Arc<BTreeMap<String, process::Route>>,
    origin: Origin,
    pool: ConnectionPool,
    certificates: Certificates,
}

impl Gateway {
    /// Returns the gateway of `gateway`'s routes on `endpoint`, the host's, which serves an app
    /// its own host runs through `origin`; each certificate comes from Let's Encrypt and is kept
    /// below `cache`, with the ACME account's key, and read from there at start.
    ///
    /// # Errors
    ///
    /// [`Error::Domain`](crate::Error::Domain) for a route's domain that is no DNS name.
    pub fn new(
        endpoint: Endpoint,
        gateway: &process::Gateway,
        origin: Origin,
        cache: impl Into<PathBuf>,
    ) -> Result<Gateway> {
        let cache = cache.into();
        Gateway::with_acme(endpoint, gateway, origin, |domain| {
            AcmeConfig::new([domain])
                .directory_lets_encrypt(true)
                .cache(DirCache::new(cache.clone()))
        })
    }

    /// Returns the gateway of [`Gateway::new`], each domain's ACME configuration from `acme`.
    pub(crate) fn with_acme(
        endpoint: Endpoint,
        gateway: &process::Gateway,
        origin: Origin,
        acme: impl Fn(&str) -> AcmeConfig<io::Error>,
    ) -> Result<Gateway> {
        let (certificates, acme) = Certificates::new(gateway.routes.keys(), acme)?;
        let mut options = connection_pool::Options::default();
        options.connect_timeout = CONNECT;
        let edge = Edge {
            pool: ConnectionPool::new(endpoint.clone(), ALPN, options),
            endpoint,
            routes: Arc::new(gateway.routes.clone()),
            origin,
            certificates,
        };
        Ok(Gateway { edge, acme })
    }

    /// Serves `http`, port 80, and `https`, port 443, until dropped: each connection on its own
    /// task, a failed accept retried after a pause, while each domain's certificate is obtained
    /// and renewed.
    pub async fn serve(self, http: TcpListener, https: TcpListener) -> Infallible {
        let mut certificates = JoinSet::new();
        for (domain, state) in self.acme {
            certificates.spawn(tls::obtain(domain, state));
        }
        let (redirects, edge) = (self.edge.clone(), self.edge);
        tokio::select! {
            never = accept(http, move |tcp, _| redirects.clone().redirect(tcp)) => never,
            never = accept(https, move |tcp, client| edge.clone().tls(tcp, client)) => never,
        }
    }
}

impl Edge {
    /// Answers each request of `tcp` with `308` to its `https` URL, for a domain served here.
    async fn redirect(self, tcp: tokio::net::TcpStream) {
        let service = hyper::service::service_fn(move |request: Request<Incoming>| {
            let domain = domain(&request).filter(|domain| self.certificates.serves(domain));
            let response = match domain {
                Some(domain) => {
                    let path = request
                        .uri()
                        .path_and_query()
                        .map_or("/", PathAndQuery::as_str);
                    let mut response = answer(StatusCode::PERMANENT_REDIRECT, String::new());
                    let location = HeaderValue::try_from(format!("https://{domain}{path}"));
                    let location = location.expect("a domain and a path make a header value");
                    response.headers_mut().insert(header::LOCATION, location);
                    response
                }
                None => answer(StatusCode::NOT_FOUND, "no app at this name".to_owned()),
            };
            std::future::ready(Ok::<_, Infallible>(response))
        });
        let served = hyper::server::conn::http1::Builder::new()
            .serve_connection(TokioIo::new(tcp), service)
            .await;
        if let Err(error) = served {
            debug!(error = %Report::new(&error), "connection on port 80 ended");
        }
    }

    /// Completes `tcp`'s handshake and forwards each of its requests, from `client`.
    async fn tls(self, tcp: tokio::net::TcpStream, client: SocketAddr) {
        let (tls, domain) = match self.certificates.accept(tcp).await {
            Ok(Some(accepted)) => accepted,
            Ok(None) => return,
            Err(error) => {
                debug!(%client, error = %Report::new(&error), "failed TLS handshake");
                return;
            }
        };
        let service = hyper::service::service_fn(move |request: Request<Incoming>| {
            let gateway = self.clone();
            let domain = domain.clone();
            async move { Ok::<_, Infallible>(gateway.forward(&domain, request, client).await) }
        });
        let served = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new())
            .serve_connection(TokioIo::new(tls), service)
            .await;
        if let Err(error) = served {
            debug!(%client, error = %Report::new(error.as_ref()), "connection on port 443 ended");
        }
    }

    /// Forwards `request`, which `client` sent over a connection to `domain`, to the first host
    /// of `domain`'s app that answers: `421` for a request naming another domain, `502` when no
    /// host answers.
    async fn forward(
        &self,
        domain: &str,
        request: Request<Incoming>,
        client: SocketAddr,
    ) -> Response<Body> {
        if self::domain(&request).is_some_and(|named| named != domain) {
            return answer(
                StatusCode::MISDIRECTED_REQUEST,
                format!("connection is to `{domain}`"),
            );
        }
        let route = &self.routes[domain];
        let request = forwarded(request, domain, client);
        let caller = Caller::Client(client);
        for host in &route.hosts {
            if EndpointId::from(*host) == self.endpoint.id() {
                return self.origin.handle(request, caller).await;
            }
            match self.sender(*host).await {
                Ok(mut sender) => {
                    let request = request.map(boxed);
                    return match sender.send_request(request).await {
                        Ok(response) => without_hop_by_hop(response.map(boxed)),
                        Err(error) => {
                            warn!(app = %route.app, %host, error = %Report::new(&error), "failed to forward a request");
                            answer(
                                StatusCode::BAD_GATEWAY,
                                format!("app `{}` failed to answer", route.app),
                            )
                        }
                    };
                }
                Err(error) => {
                    warn!(app = %route.app, %host, error = %Report::new(error.as_ref()), "failed to reach a host");
                }
            }
        }
        answer(
            StatusCode::BAD_GATEWAY,
            format!("no host of app `{}` answered", route.app),
        )
    }

    /// Returns a sender of one request over a new stream to `host`, on the pool's connection.
    async fn sender(
        &self,
        host: Id<Host>,
    ) -> Result<
        hyper::client::conn::http1::SendRequest<Body>,
        Box<dyn std::error::Error + Send + Sync>,
    > {
        let connection = self.pool.get_or_connect(host.into()).await?;
        let (send, receive) = connection.open_bi().await?;
        let stream = TokioIo::new(tokio::io::join(receive, send));
        let (sender, driver) = hyper::client::conn::http1::handshake(stream).await?;
        tokio::spawn(async move {
            // The pool keeps the connection while this reference lives: until the exchange ends.
            let _connection = connection;
            if let Err(error) = driver.await {
                debug!(%host, error = %Report::new(&error), "stream of {ALPN:?} ended");
            }
        });
        Ok(sender)
    }
}

/// Accepts each connection of `listener`, handing it to `serve` on its own task.
async fn accept<F, S>(listener: TcpListener, serve: S) -> Infallible
where
    S: Fn(tokio::net::TcpStream, SocketAddr) -> F,
    F: Future<Output = ()> + Send + 'static,
{
    loop {
        match listener.accept().await {
            Ok((tcp, client)) => {
                let client = SocketAddr::new(client.ip().to_canonical(), client.port());
                tokio::spawn(serve(tcp, client));
            }
            Err(error) => {
                warn!(error = %Report::new(&error), "failed to accept a connection");
                tokio::time::sleep(ACCEPT_ERROR).await;
            }
        }
    }
}

/// Returns the domain `request` names: its URI's host, or else its `Host` header's, without a
/// port.
fn domain<B>(request: &Request<B>) -> Option<&str> {
    let host = request.uri().host().or_else(|| {
        let host = request.headers().get(header::HOST)?.to_str().ok()?;
        host.split(':').next()
    })?;
    Some(host)
}

/// Returns `request` as the origin is handed it: HTTP/1.1 to its path at `Host: <domain>`,
/// without the headers of the client's connection, and naming `client` in `Forwarded`.
fn forwarded(
    mut request: Request<Incoming>,
    domain: &str,
    client: SocketAddr,
) -> Request<Incoming> {
    let path = request.uri().path_and_query().cloned();
    *request.uri_mut() = Uri::from(path.unwrap_or_else(|| PathAndQuery::from_static("/")));
    *request.version_mut() = Version::HTTP_11;
    let headers = request.headers_mut();
    strip(headers);
    let host = HeaderValue::try_from(domain).expect("a domain is a header value");
    headers.insert(header::HOST, host);
    let named = HeaderValue::try_from(format!("for=\"{client}\""));
    headers.insert(
        header::FORWARDED,
        named.expect("an address is a header value"),
    );
    request
}

/// Returns `response` without the headers of the origin's connection.
fn without_hop_by_hop(mut response: Response<Body>) -> Response<Body> {
    strip(response.headers_mut());
    response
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
