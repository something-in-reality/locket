//! The engine, the linker an app is instantiated against, and a request's way through an instance.

use std::fmt;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Instant;

use bytes::Bytes;
use http::header::{FORWARDED, HeaderName, HeaderValue};
use http_body_util::BodyExt as _;
use http_body_util::combinators::UnsyncBoxBody;
use std::collections::BTreeMap;

use identity::Name;
use iroh_base::EndpointId;
use log::Record;
use protocol::app::Entry;
use tokio::time::Sleep;
use wasmtime::component::types::Type;
use wasmtime::component::{
    Component, ComponentExportIndex, HasSelf, InstancePre, Linker, ResourceTable, TaskGroupId, Val,
};
use wasmtime::{
    Config, Engine, InstanceAllocationStrategy, PoolingAllocationConfig, Store, StoreContextMut,
};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};
use wasmtime_wasi_http::handler::{
    ExpirationError, HandlerState, Instance, InstantiationError, Proxy, ProxyHandler, ShouldAccept,
    WorkerExpiration, WorkerState, WorkerStatus,
};
use wasmtime_wasi_http::p3::bindings::ServicePre;
use wasmtime_wasi_http::{
    ErrorResponse, RequestOptions, WasiBody, WasiHttpCtx, WasiHttpCtxView, WasiHttpHooks,
    WasiHttpView,
};

use crate::body::{Bounded, Side};
use crate::error::{Error, Result, Source};
use crate::handler::{self, Call, Handled, bindings};
use crate::stdio::Output;
use crate::topic::{self, Topics};
use crate::{EPOCH, HANDLE, MEMORY, REQUESTS_PER_INSTANCE, RESPONSE};

/// A response's body as an app sends it, bounded by [`IDLE`](crate::IDLE).
pub type Body = UnsyncBoxBody<Bytes, Error>;

/// The headers a caller may set that name a client; an app is handed one `Forwarded` instead.
const CLIENT_HEADERS: [HeaderName; 4] = [
    FORWARDED,
    HeaderName::from_static("x-forwarded-for"),
    HeaderName::from_static("x-forwarded-host"),
    HeaderName::from_static("x-forwarded-proto"),
];

/// The engine every app of a process shares, with its linker.
///
/// Dropping the last `Apps` and every [`App`] loaded from it ends the epoch thread.
#[derive(Clone)]
pub struct Apps {
    engine: Engine,
    linker: Arc<Linker<Host>>,
}

impl fmt::Debug for Apps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Apps").finish_non_exhaustive()
    }
}

impl Apps {
    /// Creates the engine, each instance's memory bounded at [`MEMORY`], as
    /// [`Apps::with_memory`].
    ///
    /// # Errors
    ///
    /// Those of [`Apps::with_memory`].
    pub fn new() -> Result<Apps> {
        Apps::with_memory(MEMORY)
    }

    /// Creates the engine, its pool of instances, each instance's linear memory bounded at
    /// `memory` bytes, its linker and the thread advancing its epoch.
    ///
    /// # Errors
    ///
    /// [`Error::Engine`] if wasmtime refuses the configuration or the pool's reservation, or the
    /// thread cannot be spawned.
    pub fn with_memory(memory: usize) -> Result<Apps> {
        let refused = |source: wasmtime::Error| Error::Engine {
            source: source.into(),
        };
        let mut pool = PoolingAllocationConfig::default();
        pool.max_memory_size(memory);
        let mut config = Config::new();
        config
            .epoch_interruption(true)
            .allocation_strategy(InstanceAllocationStrategy::Pooling(pool));
        let engine = Engine::new(&config).map_err(refused)?;
        let mut linker = Linker::new(&engine);
        wasmtime_wasi::p3::cli::add_to_linker(&mut linker).map_err(refused)?;
        wasmtime_wasi::p3::clocks::add_to_linker(&mut linker).map_err(refused)?;
        wasmtime_wasi::p3::random::add_to_linker(&mut linker).map_err(refused)?;
        wasmtime_wasi_http::p3::add_to_linker(&mut linker).map_err(refused)?;
        bindings::App::add_to_linker::<_, HasSelf<Host>>(&mut linker, |host| host)
            .map_err(refused)?;
        let weak = engine.weak();
        std::thread::Builder::new()
            .name("app-epoch".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(EPOCH);
                    match weak.upgrade() {
                        Some(engine) => engine.increment_epoch(),
                        None => break,
                    }
                }
            })
            .map_err(|source| Error::Engine {
                source: source.into(),
            })?;
        Ok(Apps {
            engine,
            linker: Arc::new(linker),
        })
    }

    /// Compiles the component at `path` as app `name` and links it, each topic it imports
    /// appending to the call's records.
    ///
    /// # Errors
    ///
    /// [`Error::Compile`] if the file is no component, and [`Error::Link`] if its topics are
    /// refused, it imports what the linker lacks, or it exports neither `wasi:http/handler` nor a
    /// topic.
    pub fn load(&self, name: Name, path: &Path) -> Result<App> {
        let component =
            Component::from_file(&self.engine, path).map_err(|source| Error::Compile {
                path: path.to_owned(),
                source: source.into(),
            })?;
        let link = |source: Source| Error::Link {
            app: name.clone(),
            source,
        };
        let topics = Topics::of(&name, &self.engine, &component.component_type());
        let topics = topics.map_err(|refused| link(refused.into()))?;
        let mut linker = Linker::clone(&self.linker);
        for (output, interface) in &topics.outputs {
            let mut instance = linker
                .instance(interface)
                .map_err(|source| link(source.into()))?;
            let appender = handler::appender(output.clone());
            let defined = instance.func_new_concurrent(topic::HANDLE, appender);
            defined.map_err(|source| link(source.into()))?;
        }
        let pre = linker
            .instantiate_pre(&component)
            .map_err(|source| link(source.into()))?;
        let service = ServicePre::new(pre.clone()).ok();
        let handler = |interface: &String| {
            let instance = component.get_export_index(None, interface.as_str());
            let instance = instance.expect("an export the component's type names");
            let handle = component.get_export_index(Some(&instance), topic::HANDLE);
            handle.expect("a topic's `handle`, checked by its shape")
        };
        let inputs: BTreeMap<String, ComponentExportIndex> = topics
            .inputs
            .iter()
            .map(|(input, interface)| (input.clone(), handler(interface)))
            .collect();
        if service.is_none() && inputs.is_empty() {
            return Err(link(
                "exports neither `wasi:http/handler` nor a topic".into(),
            ));
        }
        Ok(App {
            name: name.clone(),
            engine: self.engine.clone(),
            service: service.map(|pre| {
                ProxyHandler::new(Instances {
                    app: name,
                    engine: self.engine.clone(),
                    pre,
                })
            }),
            pre,
            inputs,
        })
    }
}

/// A loaded app: the instances that answer its requests, and those handed the records of its
/// inputs.
#[derive(Clone)]
pub struct App {
    name: Name,
    engine: Engine,
    service: Option<ProxyHandler<Instances>>,
    pre: InstancePre<Host>,
    inputs: BTreeMap<String, ComponentExportIndex>,
}
impl fmt::Debug for App {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("App")
            .field("name", self.name())
            .finish_non_exhaustive()
    }
}

impl App {
    /// Returns the app's name.
    pub fn name(&self) -> &Name {
        &self.name
    }

    /// Returns whether the app answers HTTP requests: it exports `wasi:http/handler`.
    pub fn serves(&self) -> bool {
        self.service.is_some()
    }

    /// Answers `request` from `caller` in a new instance.
    ///
    /// The app is handed the request with one `Forwarded` header naming `caller`, and its body
    /// bounded by [`BODY`](crate::BODY) and [`IDLE`](crate::IDLE). A `HEAD` request's response
    /// carries no body.
    ///
    /// # Errors
    ///
    /// [`Error::Unexported`] if the app exports no `wasi:http/handler`, [`Error::Refused`] for a
    /// request that names no host, [`Error::Instantiate`] if no instance can be created,
    /// [`Error::Expired`] if the app sends no headers within [`RESPONSE`], and [`Error::Failed`]
    /// if it traps or answers with an error code.
    pub async fn handle<B>(
        &self,
        mut request: http::Request<B>,
        caller: Caller,
    ) -> Result<http::Response<Body>>
    where
        B: http_body::Body<Data = Bytes> + Send + 'static,
        B::Error: Into<wasmtime_wasi_http::Error>,
    {
        let service = self.service.as_ref().ok_or_else(|| Error::Unexported {
            app: self.name.clone(),
            export: "wasi:http/handler".to_owned(),
        })?;
        let headers = request.headers_mut();
        for name in &CLIENT_HEADERS {
            headers.remove(name);
        }
        headers.insert(FORWARDED, caller.forwarded());
        let head = request.method() == http::Method::HEAD;
        let request = request
            .map(|body| Bounded::new(Side::Request, body.map_err(Into::into)).boxed_unsync());
        let response = service
            .handle((), request)
            .await
            .map_err(|error| self.refused(error))?;
        Ok(response.map(|body| {
            if head {
                drop(body);
                return http_body_util::Empty::new()
                    .map_err(|never| match never {})
                    .boxed_unsync();
            }
            Bounded::new(Side::Response, body)
                .map_err(|source| Error::Body { source })
                .boxed_unsync()
        }))
    }

    /// Returns the error `ProxyHandler::handle` answered with as this crate's.
    fn refused(&self, error: wasmtime::Error) -> Error {
        let app = self.name().clone();
        if let Some(response) = error.downcast_ref::<ErrorResponse>() {
            Error::Refused {
                status: response.status(),
            }
        } else if error.is::<ExpirationError>() {
            Error::Expired {
                app,
                bound: RESPONSE,
            }
        } else if error.is::<InstantiationError<()>>() {
            Error::Instantiate {
                app,
                source: error.into(),
            }
        } else {
            Error::Failed {
                app,
                source: error.into(),
            }
        }
    }
}

impl App {
    /// Returns the app's inputs: each topic, `<producer>/<topic>`, whose records it is handed.
    pub fn inputs(&self) -> impl Iterator<Item = &str> {
        self.inputs.keys().map(String::as_str)
    }

    /// Hands `record` of `topic`, one of the app's inputs, to its `handle` in a new instance,
    /// which reaches the blobs through `context`, and returns what the app answered and appended.
    ///
    /// The record's value is parsed as the type the app's `handle` takes, and each record the app
    /// appends is written as the WAVE text of the value its import of the topic took. The
    /// instance may read the blobs `record` names and those it adds; each record it appends may
    /// name only those.
    ///
    /// # Errors
    ///
    /// [`Error::Unexported`] if `topic` is none of the app's inputs, [`Error::Invalid`] if the
    /// record's value is no value of the type the app takes, [`Error::Instantiate`] if no
    /// instance can be created, [`Error::Expired`] if the app answers nothing within
    /// [`HANDLE`], and [`Error::Failed`] if it traps, the host fails a call of its, or it appends
    /// a record the host refuses.
    pub async fn handle_record(
        &self,
        topic: &str,
        record: &Record<Entry>,
        context: handler::Context,
    ) -> Result<Handled> {
        let app = self.name.clone();
        let handle = *self.inputs.get(topic).ok_or_else(|| Error::Unexported {
            app: app.clone(),
            export: topic.to_owned(),
        })?;
        let mut host = Host::new(&app);
        host.call = Some(Call::new(context, &record.payload));
        let mut store = Store::new(&self.engine, host);
        store.epoch_deadline_async_yield_and_update(1);
        let instance = self
            .pre
            .instantiate_async(&mut store)
            .await
            .map_err(|source| Error::Instantiate {
                app: app.clone(),
                source: source.into(),
            })?;
        let handle = instance
            .get_func(&mut store, handle)
            .expect("the export the component's type names");
        let value = match handle.ty(&store).params().nth(1) {
            Some((_, Type::Option(value))) => value.ty(),
            _ => unreachable!("a topic's shape is checked at load"),
        };
        let params = handler::params(&record.payload, &value).map_err(|source| Error::Invalid {
            app: app.clone(),
            topic: topic.to_owned(),
            source,
        })?;
        let failed = |source: Source| Error::Failed {
            app: app.clone(),
            source,
        };
        let call = store.run_concurrent(async move |accessor| {
            let mut results = [Val::Bool(false)];
            handle
                .call_concurrent(accessor, &params, &mut results)
                .await?;
            wasmtime::Result::Ok(results)
        });
        let [result] = tokio::time::timeout(HANDLE, call)
            .await
            .map_err(|_| Error::Expired {
                app: app.clone(),
                bound: HANDLE,
            })?
            .and_then(|results| results)
            .map_err(|source| failed(source.into()))?;
        let call = store
            .data_mut()
            .call
            .take()
            .expect("the call is the store's until it ends");
        Ok(call
            .answer(&result)
            .expect("a topic's result, its shape checked at load"))
    }
}

/// Who sent a request: a client ingress took it from, or an endpoint of the locket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// A client on the internet, at its address.
    Client(SocketAddr),
    /// An endpoint, authenticated by iroh.
    Endpoint(EndpointId),
}

impl Caller {
    /// Returns the `Forwarded` header naming the caller (RFC 7239): its address, or its id as an
    /// obfuscated identifier.
    #[must_use]
    pub fn forwarded(&self) -> HeaderValue {
        let value = match self {
            Caller::Client(address) => format!("for=\"{address}\""),
            Caller::Endpoint(id) => format!("for=_{id}"),
        };
        HeaderValue::try_from(value).expect("an address or an id is a header value")
    }

    /// Returns the caller `forwarded` names, a `Forwarded` header as [`Caller::forwarded`]
    /// writes it, or `None` for any other header.
    #[must_use]
    pub fn from_forwarded(forwarded: &HeaderValue) -> Option<Caller> {
        let node = forwarded.to_str().ok()?.strip_prefix("for=")?;
        match node.strip_prefix('_') {
            Some(id) => id.parse().ok().map(Caller::Endpoint),
            None => {
                let address = node.strip_prefix('"')?.strip_suffix('"')?;
                address.parse().ok().map(Caller::Client)
            }
        }
    }
}

/// What an instance's store holds: WASI's contexts, the table of its resources, and the call of
/// its handler, if it is handed a record.
pub(crate) struct Host {
    wasi: WasiCtx,
    http: WasiHttpCtx,
    table: ResourceTable,
    hooks: Hooks,
    pub(crate) call: Option<Call>,
}

impl Host {
    /// Returns the store of an instance of app `app`.
    fn new(app: &Name) -> Host {
        Host {
            wasi: WasiCtxBuilder::new()
                .stdout(Output::stdout(app.clone()))
                .stderr(Output::stderr(app.clone()))
                .build(),
            http: WasiHttpCtx::new(),
            table: ResourceTable::new(),
            hooks: Hooks,
            call: None,
        }
    }
}

impl WasiView for Host {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl WasiHttpView for Host {
    fn http(&mut self) -> WasiHttpCtxView<'_> {
        WasiHttpCtxView {
            hooks: &mut self.hooks,
            table: &mut self.table,
            ctx: &mut self.http,
        }
    }
}

/// The host's answers to an app's `wasi:http/client`: every request is denied.
struct Hooks;

impl WasiHttpHooks for Hooks {
    fn send_request(
        &mut self,
        _: http::Request<WasiBody>,
        _: Option<RequestOptions>,
        _: Box<dyn Future<Output = Result<(), wasmtime_wasi_http::Error>> + Send>,
    ) -> Box<
        dyn Future<
                Output = Result<
                    (
                        http::Response<WasiBody>,
                        Box<dyn Future<Output = Result<(), wasmtime_wasi_http::Error>> + Send>,
                    ),
                    wasmtime_wasi_http::Error,
                >,
            > + Send,
    > {
        Box::new(std::future::ready(Err(
            wasmtime_wasi_http::Error::HttpRequestDenied,
        )))
    }
}

/// How an app's instances are made: [`ProxyHandler`]'s state.
struct Instances {
    app: Name,
    engine: Engine,
    pre: ServicePre<Host>,
}

impl HandlerState for Instances {
    type StoreData = Host;
    type WorkerExpiration = Expiration;
    type WorkerState = Worker;

    async fn instantiate(&self) -> wasmtime::Result<Instance<Host, Expiration, Worker>> {
        let mut store = Store::new(&self.engine, Host::new(&self.app));
        store.epoch_deadline_async_yield_and_update(1);
        let proxy = Proxy::P3(self.pre.instantiate_async(&mut store).await?);
        Ok(Instance {
            store,
            proxy,
            view: <Host as WasiHttpView>::http,
            expiration: Expiration {
                deadline: Box::pin(tokio::time::sleep(RESPONSE)),
                start: None,
            },
            state: Worker {
                app: self.app.clone(),
            },
        })
    }
}

/// One instance's lifetime: [`REQUESTS_PER_INSTANCE`] requests, each given [`RESPONSE`].
struct Worker {
    app: Name,
}

impl WorkerState for Worker {
    type StoreData = Host;
    type RequestData = ();

    fn should_accept_request(&self, _: usize, total: usize) -> ShouldAccept {
        if total < REQUESTS_PER_INSTANCE {
            ShouldAccept::Yes
        } else {
            ShouldAccept::Never
        }
    }

    fn on_request_start(
        &self,
        _: StoreContextMut<'_, Host>,
        (): (),
        _: TaskGroupId,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + Sync>> {
        Box::pin(tokio::time::sleep(RESPONSE))
    }

    fn drop(&self, _: Store<Host>, result: wasmtime::Result<()>) {
        if let Err(error) = result {
            tracing::warn!(app = %self.app, error = %format_args!("{error:#}"), "instance ended");
        }
    }
}

/// The deadline of an instance whose app runs without yielding to its event loop: [`RESPONSE`]
/// after the request it is answering started.
struct Expiration {
    deadline: Pin<Box<Sleep>>,
    start: Option<Instant>,
}

impl WorkerExpiration for Expiration {
    fn poll(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        status: WorkerStatus,
        start: Instant,
    ) -> Poll<()> {
        let this = self.get_mut();
        match status {
            WorkerStatus::Requests => {
                if this.start != Some(start) {
                    this.start = Some(start);
                    this.deadline
                        .as_mut()
                        .reset(tokio::time::Instant::from_std(start + RESPONSE));
                }
                this.deadline.as_mut().poll(cx)
            }
            WorkerStatus::PostReturn | WorkerStatus::Idle => Poll::Pending,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Loads `bytes` from a file as app `app`.
    fn load(apps: &Apps, bytes: &[u8]) -> Result<App> {
        let file = tempfile::NamedTempFile::new().expect("a file");
        std::fs::write(file.path(), bytes).expect("the file is written");
        apps.load("app".parse().expect("a name"), file.path())
    }

    /// Returns the component `text` writes.
    fn component(text: &str) -> Vec<u8> {
        wat::parse_str(text).expect("a component")
    }

    // A file that is no component fails to compile; a component that imports what the linker
    // lacks, or exports no handler, fails to link.
    #[test]
    fn refuses_what_is_no_service() {
        let apps = Apps::new().expect("the engine");
        let refused = load(&apps, b"not wasm");
        assert!(matches!(refused, Err(Error::Compile { .. })), "{refused:?}");

        let filesystem = r#"(component (import "wasi:filesystem/types@0.3.2" (instance)))"#;
        let refused = load(&apps, &component(filesystem));
        assert!(matches!(refused, Err(Error::Link { .. })), "{refused:?}");
        let refused = load(&apps, &component("(component)"));
        assert!(matches!(refused, Err(Error::Link { .. })), "{refused:?}");
    }

    // A caller is named in `Forwarded` by its address, or by its endpoint id as an obfuscated
    // identifier (RFC 7239), and read back from it; another header names none.
    #[test]
    fn forwarded_names_the_caller() {
        let client = Caller::Client("[2001:db8::1]:4711".parse().expect("an address"));
        assert_eq!(client.forwarded(), "for=\"[2001:db8::1]:4711\"");
        let id = iroh_base::SecretKey::from_bytes(&[7; 32]).public();
        let endpoint = Caller::Endpoint(id);
        assert_eq!(endpoint.forwarded(), format!("for=_{id}").as_str());
        for caller in [client, endpoint] {
            assert_eq!(Caller::from_forwarded(&caller.forwarded()), Some(caller));
        }
        let other = HeaderValue::from_static("for=unknown");
        assert_eq!(Caller::from_forwarded(&other), None);
    }
}
