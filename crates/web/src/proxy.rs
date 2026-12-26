//! The connections of visitors and of other hosts, and the choice of the app.

use std::{error::Error, io, path::Path, sync::Arc, time::Duration};

use bytes::Bytes;
use http::{Request, Response, StatusCode, Uri, header};
use http_body_util::{BodyExt, Empty, Full, combinators::UnsyncBoxBody};
use hyper::{body::Incoming, client, server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use iroh::endpoint::Connection;
use iroh_util::connection_pool::Options;
use locket_core::PublicKey;
use tokio::{
    fs,
    io::{AsyncRead, AsyncWrite},
    net::TcpListener,
    time::sleep,
};

use crate::Site;

type Failure = Box<dyn Error + Send + Sync>;
type Answer = Response<UnsyncBoxBody<Bytes, Failure>>;

/// The directory of `security.acme` in NixOS with the answers to challenges.
const WEBROOT: &str = "/var/lib/acme/acme-challenge/.well-known/acme-challenge";

/// The headers that an app receives. None of them identifies the visitor.
const HEADERS: [header::HeaderName; 11] = [
    header::ACCEPT,
    header::ACCEPT_ENCODING,
    header::ACCEPT_LANGUAGE,
    header::CONTENT_ENCODING,
    header::CONTENT_TYPE,
    header::IF_MATCH,
    header::IF_MODIFIED_SINCE,
    header::IF_NONE_MATCH,
    header::IF_RANGE,
    header::IF_UNMODIFIED_SINCE,
    header::RANGE,
];

/// The options of the connections to other hosts.
pub(crate) fn pool() -> Options {
    let mut options = Options::default();
    options.connect_timeout = Duration::from_secs(10);
    options.idle_timeout = Duration::from_secs(60);
    options
}

impl Site {
    // r[address.public]
    /// Serves HTTP at the loopback address, or at all addresses while the host is public.
    pub(crate) async fn listen(self: &Arc<Self>, port: u16) -> io::Result<()> {
        let mut state = self.state.subscribe();
        loop {
            let is_public = self.is_public(&state.borrow_and_update());
            let address = if is_public { "::" } else { "127.0.0.1" };
            let listener = TcpListener::bind((address, port)).await?;
            tokio::select! {
                () = self.accept(listener) => {}
                _ = state.wait_for(|state| self.is_public(state) != is_public) => {}
            }
        }
    }

    async fn accept(self: &Arc<Self>, listener: TcpListener) {
        loop {
            // A visitor can cause an error, and so can a lack of file descriptors.
            let Ok((stream, visitor)) = listener.accept().await else {
                sleep(Duration::from_secs(1)).await;
                continue;
            };
            let is_outside = !visitor.ip().to_canonical().is_loopback();
            tokio::spawn(self.clone().serve_visitor(stream, is_outside));
        }
    }

    pub(crate) async fn serve_visitor(
        self: Arc<Self>,
        stream: impl AsyncRead + AsyncWrite + Unpin,
        is_outside: bool,
    ) {
        serve(stream, |request| self.answer(request, is_outside)).await;
    }

    /// Answers a visitor with an app on this host, or on the first of its hosts that is connected.
    async fn answer(
        &self,
        mut request: Request<Incoming>,
        is_outside: bool,
    ) -> Result<Answer, Failure> {
        let host = request.headers().get(header::HOST).and_then(|host| host.to_str().ok());
        let path = request.uri().path_and_query().map_or("/", |path| path.as_str());
        let url = format!("http://{}{path}", host.unwrap_or_default());
        let Ok(url) = url.parse::<Uri>() else { return Ok(status(StatusCode::BAD_REQUEST)) };
        // The certificates of the other services of the host, by the challenge `http-01`.
        if let Some(token) = url.path().strip_prefix("/.well-known/acme-challenge/")
            && let Some(token) = Path::new(token).file_name()
            && let Ok(proof) = fs::read(Path::new(WEBROOT).join(token)).await
        {
            return Ok(Response::new(full(proof)));
        }
        *request.uri_mut() = url;

        let host = {
            let state = self.state.borrow();
            let Some((_, app)) = state.find(request.uri(), !is_outside) else {
                return Ok(status(StatusCode::NOT_FOUND));
            };
            let is_connected = |host: &&_| state.connected.contains_key(*host);
            let host = app.hosts.iter().find(is_connected).and_then(|host| state.hosts.get(host));
            // This host needs no connection to answer.
            host.copied().filter(|_| !app.hosts.contains(&self.credential.name))
        };
        let Some(host) = host else { return self.respond(request).await };
        match self.forward(host, request).await {
            Ok(response) => Ok(response.map(|body| body.map_err(Into::into).boxed_unsync())),
            Err(error) => {
                tracing::warn!("the host {} did not answer: {error}", host.fmt_short());
                Ok(status(StatusCode::BAD_GATEWAY))
            }
        }
    }

    /// Answers with an app that runs on this host.
    async fn respond(&self, request: Request<Incoming>) -> Result<Answer, Failure> {
        let app = {
            let state = self.state.borrow();
            let app = state.find(request.uri(), true);
            let app = app.filter(|(_, app)| app.hosts.contains(&self.credential.name));
            app.map(|(name, _)| name.clone())
        };
        let (mut head, body) = request.into_parts();
        // r[proxy.headers]
        let passed =
            HEADERS.into_iter().filter_map(|name| Some((name.clone(), head.headers.remove(name)?)));
        head.headers = passed.collect();
        let request = Request::from_parts(head, body.collect().await?.to_bytes());
        let response = match app {
            Some(app) => (self.respond)(app, request).await,
            None => None,
        };
        Ok(response
            .map_or_else(|| status(StatusCode::SERVICE_UNAVAILABLE), |response| response.map(full)))
    }

    /// Sends a request to another host.
    async fn forward(
        &self,
        host: PublicKey,
        request: Request<Incoming>,
    ) -> Result<Response<Incoming>, Failure> {
        let connection = self.pool.get_or_connect(host).await?;
        let (to, from) = connection.open_bi().await?;
        let stream = TokioIo::new(tokio::io::join(from, to));
        let (mut sender, exchange) = client::conn::http1::handshake(stream).await?;
        tokio::spawn(async move {
            // The pool keeps the connection while it is referenced.
            let _connection = connection;
            exchange.await
        });
        Ok(sender.send_request(request).await?)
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
async fn serve<F: Future<Output = Result<Answer, Failure>>>(
    stream: impl AsyncRead + AsyncWrite + Unpin,
    answer: impl Fn(Request<Incoming>) -> F,
) {
    let mut server = http1::Builder::new();
    server.timer(TokioTimer::new());
    if let Err(error) = server.serve_connection(TokioIo::new(stream), service_fn(answer)).await {
        tracing::debug!("a connection ended: {error}");
    }
}

fn full(body: impl Into<Bytes>) -> UnsyncBoxBody<Bytes, Failure> {
    Full::new(body.into()).map_err(Into::into).boxed_unsync()
}

fn status(status: StatusCode) -> Answer {
    let mut response = Response::new(Empty::new().map_err(Into::into).boxed_unsync());
    *response.status_mut() = status;
    response
}
