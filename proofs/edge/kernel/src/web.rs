//! `wasi:http`: a component's exported `wasi:http/handler` answered in its one instance
//! ([`Handler`]); its imported `wasi:http/handler` routed by authority to the component that holds
//! the name, naming the caller in [`CALLER`] ([`Router`]); and `wasi:http/client` sent only to the
//! hosts its grant lists, through the transport the kernel states ([`Client`]).
//!
//! Both imports are `wasmtime-wasi-http`'s own `send`, each through its own
//! [`WasiHttpHooks`]: `send_request` is where a request leaves the component.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, RwLock};

use http::{HeaderMap, HeaderValue};
use wasmtime::AsContextMut as _;
use wasmtime::component::{Accessor, Linker, Resource};
use wasmtime_wasi_http::handler::{Prepared, Proxy};
use wasmtime_wasi_http::p3::bindings::Service;
use wasmtime_wasi_http::p3::bindings::http::client::HostWithStore as _;
use wasmtime_wasi_http::p3::bindings::http::types::{ErrorCode, Request, Response};
use wasmtime_wasi_http::{Error, RequestOptions, WasiBody, WasiHttp, WasiHttpHooks, WasiHttpView};

use crate::{Instance, State};

/// The header that names a request's caller to the handler that answers it.
pub const CALLER: &str = "locket-caller";

/// A request as the kernel hands it to a handler, and its response.
pub type HttpRequest = http::Request<WasiBody>;
pub type HttpResponse = http::Response<WasiBody>;

/// What `send_request` answers: the response, and the future of its I/O.
type Sent = Box<
    dyn Future<
            Output = Result<
                (
                    HttpResponse,
                    Box<dyn Future<Output = Result<(), Error>> + Send>,
                ),
                Error,
            >,
        > + Send,
>;

/// A component's exported `wasi:http/handler`, answered in its one instance.
#[derive(Clone)]
pub struct Handler {
    instance: Arc<Instance<State>>,
    proxy: Arc<Proxy>,
}

impl Handler {
    /// Returns the handler `instance` exports.
    pub async fn new(instance: Arc<Instance<State>>) -> wasmtime::Result<Handler> {
        let exports = instance.exports;
        let service = instance
            .call(move |accessor| {
                Box::pin(
                    async move { accessor.with(|mut store| Service::new(&mut store, &exports)) },
                )
            })
            .await??;
        Ok(Handler {
            instance,
            proxy: Arc::new(Proxy::P3(service)),
        })
    }

    /// Answers `request` in the instance, concurrently with the requests in flight.
    pub async fn handle(&self, request: HttpRequest) -> wasmtime::Result<HttpResponse> {
        let proxy = Arc::clone(&self.proxy);
        let (sender, receiver) = futures::channel::oneshot::channel();
        self.instance
            .call(move |accessor| {
                Box::pin(async move {
                    let view = <State as WasiHttpView>::http;
                    let prepared = accessor.with(|mut store| {
                        Prepared::new(store.as_context_mut(), &proxy, request, view, sender)
                    });
                    // A request refused before the guest sees it is answered through `sender`.
                    if let Ok(prepared) = prepared {
                        let _ = prepared.run(accessor, std::future::pending::<()>()).await;
                    }
                })
            })
            .await?;
        receiver.await?
    }
}

/// Hands `request` to `handler` from `caller`, named in [`CALLER`] in place of any it carries.
pub async fn serve(
    handler: &Handler,
    mut request: HttpRequest,
    caller: &str,
) -> wasmtime::Result<HttpResponse> {
    name(request.headers_mut(), caller);
    handler.handle(request).await
}

/// Sets [`CALLER`] in `headers` to `caller` alone.
fn name(headers: &mut HeaderMap, caller: &str) {
    headers.remove(CALLER);
    let caller = HeaderValue::from_str(caller).expect("a caller is a header value");
    headers.insert(CALLER, caller);
}

/// The handlers of the declaration's names, by name.
pub type Routes = Arc<RwLock<BTreeMap<String, Handler>>>;

/// The hooks of a component's imported `wasi:http/handler`: a request goes to the handler of the
/// name its authority states, from the caller the component is.
#[derive(Default)]
pub struct Router {
    pub routes: Routes,
    pub caller: String,
}

impl WasiHttpHooks for Router {
    fn send_request(
        &mut self,
        mut request: HttpRequest,
        _: Option<RequestOptions>,
        _: Box<dyn Future<Output = Result<(), Error>> + Send>,
    ) -> Sent {
        let handler = request.uri().host().and_then(|host| {
            let routes = self
                .routes
                .read()
                .expect("the routes' lock is not poisoned");
            routes.get(host).cloned()
        });
        name(request.headers_mut(), &self.caller);
        Box::new(async move {
            let handler = handler.ok_or(Error::DestinationNotFound)?;
            let response = handler
                .handle(request)
                .await
                .map_err(|error| Error::InternalError(Some(format!("{error:#}"))))?;
            let io: Box<dyn Future<Output = Result<(), Error>> + Send> = Box::new(async { Ok(()) });
            Ok((response, io))
        })
    }
}

/// What sends a request to the internet: the kernel's transport, which a test states.
pub type Transport = Arc<
    dyn Fn(
            HttpRequest,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<HttpResponse, Error>> + Send>>
        + Send
        + Sync,
>;

/// The hooks of a component's `wasi:http/client`: a request goes to the internet through `send`
/// where its grant lists the request's host, and is denied otherwise.
#[derive(Default)]
pub struct Client {
    pub hosts: Vec<String>,
    pub send: Option<Transport>,
}

impl WasiHttpHooks for Client {
    fn send_request(
        &mut self,
        request: HttpRequest,
        _: Option<RequestOptions>,
        _: Box<dyn Future<Output = Result<(), Error>> + Send>,
    ) -> Sent {
        let granted = request
            .uri()
            .host()
            .is_some_and(|host| self.hosts.iter().any(|granted| granted == host));
        let send = self.send.clone();
        Box::new(async move {
            let send = send.filter(|_| granted).ok_or(Error::HttpRequestDenied)?;
            let response = send(request).await?;
            let io: Box<dyn Future<Output = Result<(), Error>> + Send> = Box::new(async { Ok(()) });
            Ok((response, io))
        })
    }
}

/// Adds the imported `wasi:http/handler` to `linker`: `wasmtime-wasi-http`'s client `send`,
/// through [`State::routed`], whose hooks are the [`Router`].
pub fn add_handler_to_linker(linker: &mut Linker<State>) -> wasmtime::Result<()> {
    linker
        .instance("wasi:http/handler@0.3.0")?
        .func_wrap_concurrent(
            "handle",
            |accessor: &Accessor<State>, (request,): (Resource<Request>,)| {
                Box::pin(async move {
                    let routed = accessor.with_getter::<WasiHttp>(State::routed);
                    let sent = WasiHttp::send(&routed, request).await;
                    let response: Result<Resource<Response>, ErrorCode> = match sent {
                        Ok(response) => Ok(response),
                        Err(error) => Err(error.downcast()?),
                    };
                    Ok((response,))
                })
            },
        )
}
