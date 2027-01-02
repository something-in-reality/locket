//! The choice of what answers a web request.

use std::{
    fmt::Display,
    io,
    net::{Ipv4Addr, SocketAddr},
    time::Duration,
};

use http::{HeaderMap, HeaderValue, Request, Response, StatusCode, Uri, header};
use http_body_util::{BodyExt, Limited};
use hyper::body::{Body, Incoming};
use locket_core::{AppName, PublicKey, Target, is_private};
use locket_net::{Protocol, Stream};
use tokio::{net::TcpStream, time::timeout};

use crate::{
    Web,
    connection::{Answer, full, pass},
};

/// The size of the body of a request to an app, in bytes. The host has it in memory.
const BODY: u32 = 10 * 1024 * 1024;

/// The size of all these bodies at a time, in bytes. [`VISITORS`](crate::listen::VISITORS) of them
/// would leave no memory for the log.
pub(crate) const BODIES: usize = 128 * 1024 * 1024;

/// The time in which another host is connected.
const CONNECT: Duration = Duration::from_secs(10);

/// The sender of a request: a program of this host, or a visitor from outside.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Visitor {
    pub(crate) address: SocketAddr,
    /// The address of this host to which the visitor is connected.
    pub(crate) local: SocketAddr,
    /// Whether the visitor uses TLS.
    pub(crate) is_secure: bool,
}

impl Visitor {
    fn is_outside(self) -> bool {
        !self.address.ip().is_loopback()
    }

    fn scheme(self) -> &'static str {
        if self.is_secure { "https" } else { "http" }
    }

    /// Returns the URL that the visitor requests.
    fn url(self, request: &Request<Incoming>) -> Result<Uri, StatusCode> {
        let host = request.headers().get(header::HOST).and_then(|host| host.to_str().ok());
        let path = request.uri().path_and_query().map_or("/", |path| path.as_str());
        let url = format!("{}://{}{path}", self.scheme(), host.unwrap_or_default());
        url.parse().map_err(|_| StatusCode::BAD_REQUEST)
    }
}

/// Connects to the service at a port of this host.
pub(crate) async fn connect(port: u16) -> io::Result<TcpStream> {
    let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
    stream.set_nodelay(true)?;
    Ok(stream)
}

impl Web {
    // r[proxy.match]
    /// Returns what answers at the longest address with which the name and the path begin, in whole
    /// segments, and the host where it does, if that is not this one.
    pub(crate) fn target(
        &self,
        name: &str,
        path: &str,
    ) -> Result<(Target, Option<PublicKey>), StatusCode> {
        let url = format!("{}{path}", name.to_ascii_lowercase());
        let state = self.state.borrow();
        let matching = state.declared.routes.iter().filter(|(address, _)| {
            let rest = url.strip_prefix(address.trim_end_matches('/'));
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        });
        let longest = matching.max_by_key(|(address, _)| address.len());
        let (_, route) = longest.ok_or(StatusCode::NOT_FOUND)?;
        let host = if route.hosts.contains(&self.credential.name) {
            None
        } else {
            let connected = route.hosts.iter().find(|host| state.connected.contains_key(host));
            let host = connected.and_then(|host| state.id(host));
            Some(host.ok_or(StatusCode::SERVICE_UNAVAILABLE)?)
        };
        Ok((route.target.clone(), host))
    }

    /// Opens a stream to another host.
    pub(crate) async fn stream(&self, host: PublicKey, protocol: Protocol) -> io::Result<Stream> {
        timeout(CONNECT, self.net.stream(host, protocol)).await?
    }

    /// Answers a visitor on this host, or on the first host of the address that is connected.
    pub(crate) async fn answer(&self, mut request: Request<Incoming>, visitor: Visitor) -> Answer {
        let url = visitor.url(&request)?;
        if let Some(token) = url.path().strip_prefix("/.well-known/acme-challenge/")
            && let Some(proof) = self.proof(token).await
        {
            return Ok(Response::new(full(proof)));
        }
        if url.host().is_some_and(is_private) {
            // r[proxy.private]
            if visitor.is_outside() {
                return Err(StatusCode::NOT_FOUND);
            }
            // r[proxy.same-origin]
            if is_cross_site(&url, request.headers()) {
                return Err(StatusCode::FORBIDDEN);
            }
        }
        let (target, host) = self.target(url.host().unwrap_or_default(), url.path())?;
        if !visitor.is_secure && (visitor.is_outside() || matches!(target, Target::Tls(_))) {
            let url = url.to_string().replacen("http", "https", 1);
            let response = Response::builder().status(StatusCode::PERMANENT_REDIRECT);
            let response = response.header(header::LOCATION, url).body(full(""));
            return response.map_err(|_| StatusCode::BAD_REQUEST);
        }
        // r[proxy.visitor]
        let address =
            visitor.address.ip().to_string().try_into().expect("an address is a valid header");
        let headers = request.headers_mut();
        headers.insert("x-forwarded-for", address);
        headers.insert("x-forwarded-proto", HeaderValue::from_static(visitor.scheme()));
        *request.uri_mut() = url;
        let Some(host) = host else { return self.respond(target, request).await };
        let stream = self.stream(host, Protocol::Web).await.map_err(gateway)?;
        pass(stream, request).await.map_err(gateway)
    }

    /// Answers a request that another host passes to this one, which does not pass it on.
    pub(crate) async fn answer_host(&self, request: Request<Incoming>) -> Answer {
        let url = request.uri();
        match self.target(url.host().unwrap_or_default(), url.path()) {
            Ok((target, None)) => self.respond(target, request).await,
            // One of the two hosts has a newer configuration.
            _ => Err(StatusCode::SERVICE_UNAVAILABLE),
        }
    }

    /// Answers with an app or a service that runs on this host.
    async fn respond(&self, target: Target, mut request: Request<Incoming>) -> Answer {
        match target {
            Target::App(app) => self.respond_app(app, request).await,
            Target::Port(port) => {
                let path = request.uri().path_and_query().cloned();
                *request.uri_mut() = path.map_or_default(Uri::from);
                let stream = connect(port).await.map_err(gateway)?;
                pass(stream, request).await.map_err(gateway)
            }
            // The visitor has asked for another name in the TLS handshake.
            Target::Tls(_) => Err(StatusCode::MISDIRECTED_REQUEST),
        }
    }

    async fn respond_app(&self, app: AppName, request: Request<Incoming>) -> Answer {
        let (mut head, body) = request.into_parts();
        // r[proxy.headers]
        let headers = head.headers.iter().filter(|(name, _)| is_passed(name.as_str()));
        head.headers = headers.map(|(name, value)| (name.clone(), value.clone())).collect();
        // r[proxy.limit]
        let size = body.size_hint().upper().and_then(|size| size.try_into().ok());
        let _memory = self.bodies.acquire_many(size.unwrap_or(BODY).min(BODY)).await;
        let body = Limited::new(body, BODY as usize).collect().await;
        let body = body.map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?.to_bytes();
        let response = (self.respond)(app, Request::from_parts(head, body)).await;
        Ok(response.ok_or(StatusCode::SERVICE_UNAVAILABLE)?.map(full))
    }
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

/// Logs why another host or a service has not answered.
fn gateway(error: impl Display) -> StatusCode {
    tracing::warn!("a web request is not answered: {error}");
    StatusCode::BAD_GATEWAY
}
