//! apps: the component host. An app is a WebAssembly component built to WASI 0.3 that exports
//! `wasi:http/handler`, and its world is its whole interface: it imports `belmont:cluster`, the
//! system topics as typed records, `belmont:log`, the log's topics as bytes with appends to its
//! own topics under `app/<name>/`, and the `wasi:cli`, `wasi:clocks` and `wasi:random` that
//! Rust's std imports. The clock reads the Unix epoch and the generators are seeded, so a
//! response is a function of the request and the records read. A component importing anything
//! else, such as `wasi:filesystem`, fails to load, and its app answers that error.
//!
//! Each request runs in a fresh instance; an app's state is a fold of what it reads. [`Apps`]
//! serves HTTP on a listener and routes each request by its host name, `<app>.localhost` or the
//! app's domain, to the app's component when this host runs it, and over iroh, on [`ALPN`], to the
//! first of the app's hosts when it does not.
//!
//! The WIT is the crate's `wit/` directory. A guest, on `wasip3` and `wit-bindgen`:
//!
//! ```ignore
//! // Built for `wasm32-wasip3`; `apps/status` is a whole app.
//! wit_bindgen::generate!({ path: "wit", world: "belmont:app/imports", generate_all });
//! use wasip3::http::types::{ErrorCode, Request, Response};
//! struct App;
//! wasip3::http::service::export!(App);
//! impl wasip3::exports::http::handler::Guest for App {
//!     async fn handle(_: Request) -> Result<Response, ErrorCode> {
//!         let statuses = belmont::cluster::cluster::statuses(0).collect().await;
//!         let body = format!("{} statuses", statuses.len());
//!         wasip3::http_compat::http_into_wasi_response(http::Response::new(body))
//!     }
//! }
//! ```

mod component;
mod error;

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use http::{StatusCode, header};
use http_body_util::{BodyExt as _, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use identity::{EndpointId, Name};
use iroh::Endpoint;
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use log::Log;
use protocol::{Declaration, Newest, Topology};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing::{debug, warn};
use wasmtime::Engine;
use wasmtime_wasi_http::WasiBody;
use wasmtime_wasi_http::handler::ProxyHandler;

use crate::component::App;
pub use crate::error::{Error, Result};

/// The ALPN requests forwarded between hosts run on: HTTP/1.1 over each bidirectional stream.
pub const ALPN: &[u8] = b"belmont/apps/1";

/// The component host: each app's component this host runs, the cluster's declaration that
/// places the apps, and the endpoint that forwards a request to another host.
///
/// [`Apps::serve`] answers HTTP on a listener; as a [`ProtocolHandler`] on [`ALPN`], `Apps`
/// answers the requests other hosts forward.
///
/// # Examples
///
/// ```no_run
/// # async fn run(
/// #     log: log::Log,
/// #     endpoint: iroh::Endpoint,
/// #     declarations: tokio::sync::watch::Receiver<protocol::Newest<protocol::Declaration>>,
/// # ) -> anyhow::Result<()> {
/// use std::path::Path;
///
/// use apps::Apps;
/// use iroh::protocol::Router;
/// use tokio::net::TcpListener;
///
/// let apps = Apps::new(Path::new("/run/belmont/apps"), log, endpoint.clone(), declarations)?;
/// let router = Router::builder(endpoint).accept(apps::ALPN, apps.clone()).spawn();
/// apps.serve(TcpListener::bind("127.0.0.1:80").await?).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct Apps(Arc<Inner>);

struct Inner {
    /// Each component by its app's name, prepared, or the error that refused it.
    apps: BTreeMap<Name, std::result::Result<ProxyHandler<App>, String>>,
    endpoint: Endpoint,
    declarations: watch::Receiver<Newest<Declaration>>,
}

impl fmt::Debug for Apps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Apps")
            .field("apps", &self.0.apps.keys().collect::<Vec<_>>())
            .field("endpoint", &self.0.endpoint.id())
            .finish_non_exhaustive()
    }
}

/// Where a request goes.
enum Route {
    /// To this host's component of the app.
    Local(Name),
    /// To another host, which runs the app.
    Forward(EndpointId),
    /// Nowhere: answered with this status and text.
    Answer(StatusCode, String),
}

impl Apps {
    /// Loads each component in `components`, a directory of `<app>.wasm` files, reading through
    /// `log`, and returns the host of the apps that `declarations`' newest topology places,
    /// forwarding with `endpoint`.
    ///
    /// A component that fails to compile or imports an interface outside an app's world is
    /// logged, and its app answers each request with that error.
    ///
    /// # Errors
    ///
    /// [`Error::Components`] when the directory is unreadable, and [`Error::Name`] when an entry
    /// is other than `<app>.wasm`.
    pub fn new(
        components: &Path,
        log: Log,
        endpoint: Endpoint,
        declarations: watch::Receiver<Newest<Declaration>>,
    ) -> Result<Apps> {
        let linker =
            component::linker(&Engine::default()).map_err(|error| Error::Linker(error.into()))?;
        let entries = std::fs::read_dir(components).map_err(|source| Error::Components {
            path: components.to_owned(),
            source,
        })?;
        let mut apps = BTreeMap::new();
        for entry in entries {
            let path = entry
                .map_err(|source| Error::Components {
                    path: components.to_owned(),
                    source,
                })?
                .path();
            let name = path
                .extension()
                .filter(|extension| *extension == "wasm")
                .and(path.file_stem())
                .and_then(|stem| stem.to_str()?.parse::<Name>().ok())
                .ok_or_else(|| Error::Name { path: path.clone() })?;
            let app = App::new(&linker, &path, &name, log.clone())
                .map(ProxyHandler::new)
                .map_err(|error| {
                    let error = format!("{error:#}");
                    warn!(app = %name, %error, "the app's component failed to load");
                    error
                });
            apps.insert(name, app);
        }
        Ok(Apps(Arc::new(Inner {
            apps,
            endpoint,
            declarations,
        })))
    }

    /// Serves HTTP/1 on `listener`, routing each request by its host name.
    ///
    /// # Errors
    ///
    /// [`Error::Accept`] when accepting a connection fails.
    pub async fn serve(self, listener: TcpListener) -> Result<()> {
        loop {
            let (stream, _) = listener.accept().await.map_err(Error::Accept)?;
            tokio::spawn(self.clone().serve_connection(TokioIo::new(stream), false));
        }
    }

    /// Serves one HTTP/1 connection: requests from a client, or those another host forwards.
    async fn serve_connection<I>(self, io: I, forwarded: bool)
    where
        I: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
    {
        let service = service_fn(move |request| {
            let apps = self.clone();
            async move { Ok::<_, Infallible>(apps.respond(request, forwarded).await) }
        });
        if let Err(error) = hyper::server::conn::http1::Builder::new()
            .serve_connection(io, service)
            .await
        {
            debug!(%error, "an HTTP connection ended");
        }
    }

    /// Answers `request`: from this host's component, from another host, or with why neither.
    async fn respond(&self, request: http::Request<Incoming>, forwarded: bool) -> Response {
        match self.route(&request, forwarded) {
            Route::Local(name) => match &self.0.apps[&name] {
                Ok(handler) => {
                    let request = request.map(|body| body.map_err(Into::into).boxed_unsync());
                    handler.handle((), request).await.unwrap_or_else(|error| {
                        warn!(app = %name, error = %format!("{error:#}"), "the app failed");
                        text(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            format!("app `{name}` failed: {error:#}"),
                        )
                    })
                }
                Err(error) => text(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("app `{name}` failed to load: {error}"),
                ),
            },
            Route::Forward(host) => self.forward(host, request).await.unwrap_or_else(|error| {
                text(
                    StatusCode::BAD_GATEWAY,
                    format!("forwarding to host {host}: {error}"),
                )
            }),
            Route::Answer(status, reason) => text(status, reason),
        }
    }

    /// Returns where `request` goes, by its host name under the newest declaration's topology.
    /// A forwarded request goes only to this host's component.
    fn route<B>(&self, request: &http::Request<B>, forwarded: bool) -> Route {
        let Some(authority) = authority(request) else {
            return Route::Answer(
                StatusCode::BAD_REQUEST,
                "expected a host name in the request".to_owned(),
            );
        };
        let declarations = self.0.declarations.borrow();
        let topology = declarations
            .get()
            .map(|declaration| &declaration.payload.topology);
        let Some((name, app)) = topology.and_then(|topology| find(topology, &authority)) else {
            return Route::Answer(
                StatusCode::NOT_FOUND,
                format!("no app answers at `{authority}`"),
            );
        };
        let topology = topology.expect("an app found in the topology");
        let id = self.0.endpoint.id();
        let here = topology
            .hosts()
            .iter()
            .find(|(_, host)| EndpointId::from(**host) == id)
            .map(|(name, _)| name);
        if here.is_some_and(|here| app.hosts.contains(here)) && self.0.apps.contains_key(name) {
            return Route::Local(name.clone());
        }
        if forwarded {
            return Route::Answer(
                StatusCode::MISDIRECTED_REQUEST,
                format!("this host runs no app `{name}`"),
            );
        }
        app.hosts
            .iter()
            .find(|host| Some(*host) != here)
            .map_or_else(
                || {
                    Route::Answer(
                        StatusCode::SERVICE_UNAVAILABLE,
                        format!("app `{name}` has no host to serve it"),
                    )
                },
                |host| Route::Forward(topology.hosts()[host].into()),
            )
    }

    /// Sends `request` to `host` as HTTP/1.1 over a stream of an iroh connection, and returns its
    /// response.
    async fn forward(
        &self,
        host: EndpointId,
        request: http::Request<Incoming>,
    ) -> std::result::Result<Response, Box<dyn std::error::Error + Send + Sync>> {
        let connection = self.0.endpoint.connect(host, ALPN).await?;
        let (send, receive) = connection.open_bi().await?;
        let io = TokioIo::new(tokio::io::join(receive, send));
        let (mut sender, exchange) = hyper::client::conn::http1::handshake(io).await?;
        tokio::spawn(async move {
            if let Err(error) = exchange.await {
                debug!(%error, "a forwarded exchange ended");
            }
            drop(connection);
        });
        let response = sender.send_request(request).await?;
        Ok(response.map(|body| body.map_err(Into::into).boxed_unsync()))
    }
}

impl ProtocolHandler for Apps {
    /// Serves each bidirectional stream of `connection` as one HTTP/1.1 connection, whose
    /// requests this host's components answer.
    async fn accept(&self, connection: Connection) -> std::result::Result<(), AcceptError> {
        while let Ok((send, receive)) = connection.accept_bi().await {
            let io = TokioIo::new(tokio::io::join(receive, send));
            tokio::spawn(self.clone().serve_connection(io, true));
        }
        Ok(())
    }
}

/// A response as the listener writes it.
type Response = http::Response<WasiBody>;

/// Returns the request's host name, lowercase and without its port.
fn authority<B>(request: &http::Request<B>) -> Option<String> {
    if let Some(host) = request.uri().host() {
        return Some(host.to_ascii_lowercase());
    }
    let value = request.headers().get(header::HOST)?.to_str().ok()?;
    let authority = value.parse::<http::uri::Authority>().ok()?;
    Some(authority.host().to_ascii_lowercase())
}

/// Returns the app a host name selects: `<app>.localhost`, or the app whose domain it is.
fn find<'a>(topology: &'a Topology, authority: &str) -> Option<(&'a Name, &'a protocol::App)> {
    match authority.strip_suffix(".localhost") {
        Some(label) => topology.apps().get_key_value(&label.parse::<Name>().ok()?),
        None => topology
            .apps()
            .iter()
            .find(|(_, app)| app.domain.as_deref() == Some(authority)),
    }
}

/// Returns a response of `status` whose body is `reason`, a line of text.
fn text(status: StatusCode, reason: String) -> Response {
    let body = Full::new(Bytes::from(reason + "\n"))
        .map_err(|never| match never {})
        .boxed_unsync();
    let mut response = http::Response::new(body);
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        "text/plain; charset=utf-8".parse().expect("a header value"),
    );
    response
}
