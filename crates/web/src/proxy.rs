//! The connections of visitors and of other hosts, and the choice of the app.

use std::{convert::Infallible, fmt::Display, io, net::Ipv4Addr, sync::Arc, time::Duration};

use bytes::Bytes;
use futures::{FutureExt, future::OptionFuture};
use http::{HeaderMap, Request, Response, StatusCode, Uri, header};
use http_body_util::{BodyExt, Either, Full, Limited};
use hyper::{body::Incoming, client, server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use iroh::endpoint::Connection;
use iroh_util::connection_pool::Options;
use locket_core::{Target, is_private};
use rustls_acme::AcmeConfig;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpStream},
    time::{sleep, timeout},
};

use crate::Site;

/// A response, or the status of one without a body.
type Answer = Result<Response<Contents>, StatusCode>;
/// What an app has answered, or a response that is passed on while it arrives.
type Contents = Either<Full<Bytes>, Incoming>;

/// The size of the body of a request to an app, in bytes. The host has it in memory.
const LIMIT: usize = 10 * 1024 * 1024;

/// The number of connections of visitors at a time. The log is in this process, and would have
/// neither files nor memory left without a limit.
pub(crate) const VISITORS: usize = 128;

/// The time after which the connection of a visitor ends.
const LIFETIME: Duration = Duration::from_mins(5);

/// The options of the connections to other hosts.
pub(crate) fn pool() -> Options {
    let mut options = Options::default();
    options.connect_timeout = Duration::from_secs(10);
    options.idle_timeout = Duration::from_secs(60);
    options
}

impl Site {
    // r[address.public]
    /// Serves HTTP at the loopback address. While the host is public, it serves HTTP and HTTPS at
    /// all addresses, orders certificates, and runs a relay. The ports are those of HTTP, HTTPS and
    /// the relay.
    pub(crate) async fn listen(
        self: &Arc<Self>,
        [http, https, relay]: [u16; 3],
        order: impl Fn(&str) -> AcmeConfig<io::Error>,
    ) -> io::Result<()> {
        let mut state = self.state.subscribe();
        loop {
            let is_public = self.is_public(&state.borrow_and_update());
            let address = if is_public { "::" } else { "127.0.0.1" };
            let bind = |port| TcpListener::bind((address, port));
            let plain = bind(http).await?;
            let secure = if is_public { Some(bind(https).await?) } else { None };
            let _relay = if is_public { Some(self.relay(relay).await?) } else { None };
            tokio::select! {
                () = self.accept(plain, false) => {}
                Some(()) = OptionFuture::from(secure.map(|it| self.accept(it, true))) => {}
                () = self.obtain_certificates(&order), if is_public => {}
                _ = state.wait_for(|state| self.is_public(state) != is_public) => {}
            }
        }
    }

    async fn accept(self: &Arc<Self>, listener: TcpListener, is_secure: bool) {
        loop {
            // r[proxy.limit]
            let permit = self.visitors.clone().acquire_owned().await;
            // A visitor can cause an error, and so can a lack of file descriptors.
            let Ok((stream, visitor)) = listener.accept().await else {
                sleep(Duration::from_secs(1)).await;
                continue;
            };
            let (site, visitor) = (self.clone(), visitor.ip().to_canonical());
            tokio::spawn(timeout(LIFETIME, async move {
                let _permit = permit;
                let answer = |request| site.answer(request, !visitor.is_loopback(), is_secure);
                if !is_secure {
                    serve(stream, answer).await;
                } else if let Ok(stream) = site.tls.accept(stream).await {
                    serve(stream, answer).await;
                }
            }));
        }
    }

    /// Answers a visitor with an app on this host, or on the first of its hosts that is connected.
    /// A visitor is outside unless it is a program of this host.
    pub(crate) async fn answer(
        &self,
        mut request: Request<Incoming>,
        is_outside: bool,
        is_secure: bool,
    ) -> Answer {
        let scheme = if is_secure { "https" } else { "http" };
        let host = request.headers().get(header::HOST).and_then(|host| host.to_str().ok());
        let path = request.uri().path_and_query().map_or("/", |path| path.as_str());
        let url = format!("{scheme}://{}{path}", host.unwrap_or_default());
        let url = url.parse::<Uri>().map_err(|_| StatusCode::BAD_REQUEST)?;
        if let Some(token) = url.path().strip_prefix("/.well-known/acme-challenge/")
            && let Some(proof) = self.proof(token).await
        {
            return Ok(Response::new(full(proof)));
        }
        // r[proxy.same-origin]
        if url.host().is_some_and(is_private) && is_cross_site(&url, request.headers()) {
            return Err(StatusCode::FORBIDDEN);
        }
        let host = {
            let state = self.state.borrow();
            let route = state.find(&url, !is_outside).ok_or(StatusCode::NOT_FOUND)?;
            let is_connected = |host: &&_| state.connected.contains_key(*host);
            let host = route.hosts.iter().find(is_connected).and_then(|it| state.hosts.get(it));
            // This host needs no connection to answer.
            host.copied().filter(|_| !route.hosts.contains(&self.credential.name))
        };
        if is_outside && !is_secure {
            let url = url.to_string().replacen("http", "https", 1);
            let response = Response::builder().status(StatusCode::PERMANENT_REDIRECT);
            let response = response.header(header::LOCATION, url).body(full(""));
            return response.map_err(|_| StatusCode::BAD_REQUEST);
        }
        *request.uri_mut() = url;
        let Some(host) = host else { return self.respond(request).await };
        let connection = self.pool.get_or_connect(host).await.map_err(gateway)?;
        let (to, from) = connection.open_bi().await.map_err(gateway)?;
        // The pool keeps the connection while it is referenced.
        exchange(tokio::io::join(from, to), connection, request).await
    }

    /// Answers with an app or a service that runs on this host.
    async fn respond(&self, mut request: Request<Incoming>) -> Answer {
        let target = {
            let state = self.state.borrow();
            let route = state.find(request.uri(), true);
            let route = route.filter(|route| route.hosts.contains(&self.credential.name));
            route.ok_or(StatusCode::SERVICE_UNAVAILABLE)?.target.clone()
        };
        let app = match target {
            Target::App(app) => app,
            Target::Port(port) => {
                let path = request.uri().path_and_query().cloned();
                *request.uri_mut() = path.map_or_default(Uri::from);
                let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await;
                return exchange(stream.map_err(gateway)?, (), request).await;
            }
        };
        let (mut head, body) = request.into_parts();
        // r[proxy.headers]
        let headers = head.headers.iter().filter(|(name, _)| is_passed(name.as_str()));
        head.headers = headers.map(|(name, value)| (name.clone(), value.clone())).collect();
        // r[proxy.limit]
        let body = Limited::new(body, LIMIT).collect().await;
        let body = body.map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?.to_bytes();
        let response = (self.respond)(app, Request::from_parts(head, body)).await;
        Ok(response.ok_or(StatusCode::SERVICE_UNAVAILABLE)?.map(full))
    }

    /// Answers the requests that another host passes to this one.
    pub(crate) async fn serve_host(self: &Arc<Self>, connection: Connection) {
        while let Ok((to, from)) = connection.accept_bi().await {
            let id = connection.remote_id();
            if !self.state.borrow().hosts.values().any(|host| *host == id) {
                return connection.close(1u8.into(), b"this machine is not a host of the locket");
            }
            let site = self.clone();
            tokio::spawn(async move {
                serve(tokio::io::join(from, to), |request| site.respond(request)).await;
            });
        }
    }
}

/// Serves HTTP/1.1 on a stream.
pub(crate) async fn serve<F: Future<Output = Answer>>(
    stream: impl AsyncRead + AsyncWrite + Unpin,
    answer: impl Fn(Request<Incoming>) -> F,
) {
    let service = service_fn(|request| answer(request).map(complete).map(Ok::<_, Infallible>));
    let mut server = http1::Builder::new();
    let connection =
        server.timer(TokioTimer::new()).serve_connection(TokioIo::new(stream), service);
    if let Err(error) = connection.await {
        tracing::debug!("a connection ended: {error}");
    }
}

/// Returns the response of an answer.
fn complete(answer: Answer) -> Response<Contents> {
    answer.unwrap_or_else(|status| {
        let mut response = Response::new(full(""));
        *response.status_mut() = status;
        response
    })
}

/// Returns whether an app receives the header `name`. None of these identifies the visitor.
fn is_passed(name: &str) -> bool {
    let is_condition = name.starts_with("accept") || name.starts_with("if-");
    is_condition || ["content-encoding", "content-type", "range"].contains(&name)
}

/// Returns whether a browser has sent a request to `url` for a page of another site.
fn is_cross_site(url: &Uri, headers: &HeaderMap) -> bool {
    let site = headers.get("sec-fetch-site").is_some_and(|it| it != "same-origin" && it != "none");
    let origin = format!("http://{}", url.authority().map_or("", |it| it.as_str()));
    site || headers.get(header::ORIGIN).is_some_and(|it| *it != origin)
}

/// Sends a request on a new stream, and drops `connection` when the stream has ended.
async fn exchange(
    stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    connection: impl Send + 'static,
    request: Request<Incoming>,
) -> Answer {
    let (mut sender, exchange) =
        client::conn::http1::handshake(TokioIo::new(stream)).await.map_err(gateway)?;
    tokio::spawn(async move {
        let _connection = connection;
        exchange.await
    });
    let response = sender.send_request(request).await.map_err(gateway)?;
    Ok(response.map(Either::Right))
}

/// Logs why another host or a service has not answered.
fn gateway(error: impl Display) -> StatusCode {
    tracing::warn!("a web request is not answered: {error}");
    StatusCode::BAD_GATEWAY
}

fn full(body: impl Into<Bytes>) -> Contents {
    Either::Left(Full::new(body.into()))
}
