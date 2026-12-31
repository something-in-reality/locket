//! The connections of visitors and of other hosts, and the choice of the app.

use std::{
    convert::Infallible,
    fmt::Display,
    future::pending,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use futures::FutureExt;
use http::{HeaderMap, Request, Response, StatusCode, Uri, header};
use http_body_util::{BodyExt, Either, Full, Limited};
use hyper::{body::Incoming, client, server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use locket_core::{Target, is_private};
use locket_net::{Protocol, RELAY, Stream};
use rustls_acme::AcmeConfig;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpSocket, TcpStream},
    time::{sleep, timeout},
};

use crate::{Web, routes::route};

/// A response, or the status of one without a body.
type Answer = Result<Response<Contents>, StatusCode>;
/// What an app has answered, or a response that is passed on while it arrives.
type Contents = Either<Full<Bytes>, Incoming>;

/// The size of the body of a request to an app, in bytes. The host has it in memory.
const LIMIT: usize = 10 * 1024 * 1024;

/// The number of connections of visitors at a time. The log is in this process, and would have
/// neither files nor memory left without a limit.
pub(crate) const VISITORS: usize = 128;

/// The time in which another host is connected.
const CONNECT: Duration = Duration::from_secs(10);

/// The time after which the connection of a visitor ends.
const LIFETIME: Duration = Duration::from_mins(5);

/// Returns a listener. The one at all addresses can be beside the one at the loopback address, which
/// receives what is sent to that address.
///
/// A child process has a copy of each listener until its program begins, so the port of one that is
/// closed can still be in use. This does not prevent another one either.
pub(crate) async fn bind((address, port): (IpAddr, u16)) -> io::Result<TcpListener> {
    let socket = if address.is_ipv4() { TcpSocket::new_v4() } else { TcpSocket::new_v6() }?;
    socket.set_reuseaddr(true)?;
    socket.set_reuseport(true)?;
    socket.bind((address, port).into())?;
    socket.listen(1024)
}

/// Tries to listen at a port until it succeeds. Another program can have the port.
async fn until<T, F>(port: u16, attempt: impl Fn() -> F) -> T
where
    F: Future<Output = io::Result<T>>,
{
    loop {
        match attempt().await {
            Ok(listener) => return listener,
            Err(error) => tracing::error!("nothing is answered at port {port}: {error}"),
        }
        sleep(Duration::from_secs(5)).await;
    }
}

impl Web {
    // r[address.public]
    /// Serves HTTP at the loopback address. While the host is public, it also serves HTTP and HTTPS at
    /// all addresses, orders certificates, and runs a relay. It does not return.
    ///
    /// `bind` returns a listener at an address and a port.
    pub(crate) async fn listen<B: Future<Output = io::Result<TcpListener>>>(
        self: &Arc<Self>,
        bind: impl Fn((IpAddr, u16)) -> B,
        order: impl Fn(&str) -> AcmeConfig<io::Error>,
    ) {
        let programs = async {
            let listener = until(80, || bind((Ipv4Addr::LOCALHOST.into(), 80))).await;
            self.accept(listener, false).await;
        };
        let visitors = || async {
            let bind = |port| bind((Ipv6Addr::UNSPECIFIED.into(), port));
            let plain = async { self.accept(until(80, || bind(80)).await, false).await };
            let secure = async { self.accept(until(443, || bind(443)).await, true).await };
            let relay = async {
                let relay = || async { self.relay(bind(RELAY).await?).await };
                let _relay = until(RELAY, relay).await;
                pending::<()>().await;
            };
            tokio::join!(plain, secure, relay, self.obtain_certificates(&order));
        };
        let public = async {
            let mut state = self.state.clone();
            loop {
                drop(state.wait_for(|state| self.is_public(state)).await);
                tokio::select! {
                    () = visitors() => {}
                    _ = state.wait_for(|state| !self.is_public(state)) => {}
                }
            }
        };
        tokio::join!(programs, public);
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
            let (web, visitor) = (self.clone(), visitor.ip().to_canonical());
            tokio::spawn(timeout(LIFETIME, async move {
                let _permit = permit;
                let answer = |request| web.answer(request, !visitor.is_loopback(), is_secure);
                if !is_secure {
                    serve(stream, answer).await;
                } else if let Ok(stream) = web.tls.accept(stream).await {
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
            let route = route(&url, &state.declared, !is_outside).ok_or(StatusCode::NOT_FOUND)?;
            let is_connected = |host: &&_| state.connected.contains_key(*host);
            let host = route.hosts.iter().find(is_connected).and_then(|it| state.id(it));
            // This host needs no connection to answer.
            host.filter(|_| !route.hosts.contains(&self.credential.name))
        };
        if is_outside && !is_secure {
            let url = url.to_string().replacen("http", "https", 1);
            let response = Response::builder().status(StatusCode::PERMANENT_REDIRECT);
            let response = response.header(header::LOCATION, url).body(full(""));
            return response.map_err(|_| StatusCode::BAD_REQUEST);
        }
        *request.uri_mut() = url;
        let Some(host) = host else { return self.respond(request).await };
        let stream = timeout(CONNECT, self.net.stream(host, Protocol::Web)).await;
        exchange(stream.map_err(gateway)?.map_err(gateway)?, request).await
    }

    /// Answers with an app or a service that runs on this host.
    async fn respond(&self, mut request: Request<Incoming>) -> Answer {
        let target = {
            let state = self.state.borrow();
            let route = route(request.uri(), &state.declared, true);
            let route = route.filter(|route| route.hosts.contains(&self.credential.name));
            route.ok_or(StatusCode::SERVICE_UNAVAILABLE)?.target.clone()
        };
        let app = match target {
            Target::App(app) => app,
            Target::Port(port) => {
                let path = request.uri().path_and_query().cloned();
                *request.uri_mut() = path.map_or_default(Uri::from);
                let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await;
                return exchange(stream.map_err(gateway)?, request).await;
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

    /// Answers a request that another host passes to this one.
    pub async fn answer_host(&self, stream: Stream) {
        serve(stream, |request| self.respond(request)).await;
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

/// Sends a request on a new stream.
async fn exchange(
    stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    request: Request<Incoming>,
) -> Answer {
    let (mut sender, exchange) =
        client::conn::http1::handshake(TokioIo::new(stream)).await.map_err(gateway)?;
    tokio::spawn(exchange);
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
