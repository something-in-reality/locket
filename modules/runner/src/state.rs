//! [`State`], what an instance's store holds, and [`Context`], what every instance of one app
//! shares.

use std::sync::Arc;

use client::identity::Name;
use http_body_util::BodyExt as _;
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client as HttpClient;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use wasmtime::component::ResourceTable;
use wasmtime::{Engine, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};
use wasmtime_wasi_config::{WasiConfig, WasiConfigVariables};
use wasmtime_wasi_http::{
    Error as HttpError, RequestOptions, WasiBody, WasiHttpCtx, WasiHttpCtxView, WasiHttpHooks,
    WasiHttpView,
};

use crate::config::{App, Outgoing};
use crate::keyvalue::{Pending, Tables};
use crate::stdio::Output;

/// The client of an app's outgoing HTTP and HTTPS, on the tree's TLS provider.
pub(crate) type Https = HttpClient<HttpsConnector<HttpConnector>, WasiBody>;

/// Returns the client of the apps' outgoing requests, trusting the web's roots.
pub(crate) fn https() -> Https {
    let roots = client::net::tls::client(webpki_roots::TLS_SERVER_ROOTS.iter().cloned().collect());
    let connector = hyper_rustls::HttpsConnectorBuilder::new()
        .with_tls_config(roots)
        .https_or_http()
        .enable_http1()
        .build();
    HttpClient::builder(TokioExecutor::new()).build(connector)
}

/// What every instance of one app shares: its name and grants, its settings and secrets, the
/// runner's tables, and the client of its outgoing requests where granted.
pub(crate) struct Context {
    pub(crate) name: Name,
    pub(crate) app: App,
    pub(crate) config: WasiConfigVariables,
    pub(crate) tables: Tables,
    pub(crate) https: Option<Https>,
}

impl std::fmt::Debug for Context {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Context")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// What an instance's store holds: WASI's contexts, its resources, its limits, its app's
/// [`Context`], and, while a watcher handles an entry, the entries it writes.
pub(crate) struct State {
    wasi: WasiCtx,
    http: WasiHttpCtx,
    pub(crate) table: ResourceTable,
    limits: StoreLimits,
    hooks: Hooks,
    pub(crate) context: Arc<Context>,
    pub(crate) pending: Option<Pending>,
}

impl State {
    /// Returns a store of an instance of `context`'s app, its memory bounded by the app's, which
    /// yields at each epoch; `pending` holds a watcher's writes until they are committed.
    pub(crate) fn store(
        engine: &Engine,
        context: Arc<Context>,
        pending: Option<Pending>,
    ) -> Store<State> {
        let mut wasi = WasiCtxBuilder::new();
        wasi.stdout(Output::stdout(context.name.clone()))
            .stderr(Output::stderr(context.name.clone()));
        if context.app.outgoing.contains(&Outgoing::Sockets) {
            wasi.inherit_network().allow_ip_name_lookup(true);
        }
        let state = State {
            wasi: wasi.build(),
            http: WasiHttpCtx::new(),
            table: ResourceTable::new(),
            limits: StoreLimitsBuilder::new()
                .memory_size(context.app.memory)
                .build(),
            hooks: Hooks {
                https: context.https.clone(),
            },
            context,
            pending,
        };
        let mut store = Store::new(engine, state);
        store.limiter(|state| &mut state.limits);
        store.epoch_deadline_async_yield_and_update(1);
        store
    }

    /// Returns the app's settings and secrets, as `wasi:config/store` reads them.
    pub(crate) fn config(&mut self) -> WasiConfig<'_> {
        WasiConfig::from(&self.context.config)
    }
}

impl WasiView for State {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl WasiHttpView for State {
    fn http(&mut self) -> WasiHttpCtxView<'_> {
        WasiHttpCtxView {
            hooks: &mut self.hooks,
            table: &mut self.table,
            ctx: &mut self.http,
        }
    }
}

/// The answers to an app's `wasi:http/client`: its requests sent where it is granted outgoing
/// HTTP, and denied otherwise.
struct Hooks {
    https: Option<Https>,
}

/// The future `wasi:http` resolves once a request's or response's body is sent.
type Sent = Box<dyn Future<Output = Result<(), HttpError>> + Send>;

impl WasiHttpHooks for Hooks {
    fn send_request(
        &mut self,
        request: http::Request<WasiBody>,
        _: Option<RequestOptions>,
        _: Sent,
    ) -> Box<dyn Future<Output = Result<(http::Response<WasiBody>, Sent), HttpError>> + Send> {
        let Some(https) = self.https.clone() else {
            return Box::new(std::future::ready(Err(HttpError::HttpRequestDenied)));
        };
        Box::new(async move {
            let response = https.request(request).await.map_err(|error| {
                HttpError::InternalError(Some(client::identity::Report::new(&error).to_string()))
            })?;
            let response = response.map(|body| body.map_err(HttpError::from).boxed_unsync());
            Ok((response, Box::new(std::future::ready(Ok(()))) as Sent))
        })
    }
}
