//! `wasi:http` beside a component's exported handler: its imported `wasi:http/handler`, routed
//! by authority to the component that serves the name ([`Router`]), and `wasi:http/client`, sent
//! only to the hosts its grant names ([`Client`]).
//!
//! Both imports are `wasmtime-wasi-http`'s own `send`, each through its own [`WasiHttpHooks`]:
//! `send_request` is where a request leaves the component.

use std::future::Future;
use std::sync::Weak;

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, StatusCode};
use http_body_util::{BodyExt as _, Full};
use locket::Principal;
use wasmtime::component::{Accessor, Linker, Resource};
use wasmtime_wasi_http::p3::bindings::http::client::HostWithStore as _;
use wasmtime_wasi_http::p3::bindings::http::types::{ErrorCode, Request, Response};
use wasmtime_wasi_http::{Error, RequestOptions, WasiHttp, WasiHttpHooks};

use crate::inner::Inner;
use crate::state::State;
use crate::wire::{HttpRequest, HttpResponse};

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

/// Returns a response of `status` with no body.
pub(crate) fn status(status: StatusCode) -> HttpResponse {
    let mut response = http::Response::new(empty());
    *response.status_mut() = status;
    response
}

/// Returns the response to a request a component's handler failed: its status where the error
/// names one, and `502 Bad Gateway` otherwise.
pub(crate) fn failed(error: &wasmtime::Error) -> HttpResponse {
    match error.downcast_ref::<wasmtime_wasi_http::ErrorResponse>() {
        Some(response) => status(response.status()),
        None => status(StatusCode::BAD_GATEWAY),
    }
}

/// Returns an empty body.
fn empty() -> crate::wire::Body {
    Full::new(Bytes::new())
        .map_err(|never| match never {})
        .boxed_unsync()
}

/// Returns the bearer token `headers` carry in `Authorization`.
pub(crate) fn bearer(headers: &HeaderMap) -> Option<&str> {
    let authorization = headers.get(http::header::AUTHORIZATION)?.to_str().ok()?;
    authorization.strip_prefix("Bearer ").map(str::trim)
}

/// Sets [`locket::PRINCIPAL`] in `headers` to `principal` alone.
pub(crate) fn name(headers: &mut HeaderMap, principal: &Principal) {
    headers.remove(locket::PRINCIPAL);
    let value = HeaderValue::try_from(principal.to_string());
    if let Ok(value) = value {
        headers.insert(locket::PRINCIPAL, value);
    }
}

/// Returns the `wasi:http` error of a request the kernel could not deliver.
pub(crate) fn unreachable(error: locket::Error) -> Error {
    match error {
        locket::Error::Retry(reason) => {
            tracing::debug!("routing failed: {reason}");
            Error::DestinationUnavailable
        }
        locket::Error::Reject(reason) => {
            tracing::debug!("routing refused: {reason}");
            Error::DestinationNotFound
        }
    }
}

/// The hooks of a component's imported `wasi:http/handler`: a request goes to the component
/// that serves the name its authority states, from the person its bearer token names.
pub(crate) struct Router {
    pub(crate) inner: Weak<Inner>,
    /// The component that sends.
    pub(crate) component: String,
}

impl WasiHttpHooks for Router {
    fn send_request(
        &mut self,
        request: HttpRequest,
        _: Option<RequestOptions>,
        _: Box<dyn Future<Output = Result<(), Error>> + Send>,
    ) -> Sent {
        let (inner, component) = (self.inner.clone(), self.component.clone());
        Box::new(async move {
            let inner = inner.upgrade().ok_or(Error::DestinationUnavailable)?;
            let response = inner.route_http(&component, request).await?;
            let io: Box<dyn Future<Output = Result<(), Error>> + Send> = Box::new(async { Ok(()) });
            Ok((response, io))
        })
    }
}

/// The hooks of a component's `wasi:http/client`: a request goes to the internet where its grant
/// names the request's host, and is denied otherwise.
pub(crate) struct Client {
    pub(crate) hosts: Vec<String>,
}

impl WasiHttpHooks for Client {
    fn send_request(
        &mut self,
        request: HttpRequest,
        options: Option<RequestOptions>,
        _: Box<dyn Future<Output = Result<(), Error>> + Send>,
    ) -> Sent {
        let granted = request
            .uri()
            .host()
            .is_some_and(|host| self.hosts.iter().any(|granted| granted == host));
        Box::new(async move {
            if !granted {
                return Err(Error::HttpRequestDenied);
            }
            let (response, io) = wasmtime_wasi_http::default_send_request(request, options).await?;
            let io: Box<dyn Future<Output = Result<(), Error>> + Send> = Box::new(io);
            Ok((response.map(|body| body.boxed_unsync()), io))
        })
    }
}

/// Defines `handle` of the import `import`, a version of `wasi:http/handler`, in `linker`:
/// `wasmtime-wasi-http`'s client `send`, through [`State::routed`], whose hooks are the
/// [`Router`].
pub(crate) fn add_handler_to_linker(
    linker: &mut Linker<State>,
    import: &str,
) -> wasmtime::Result<()> {
    linker.instance(import)?.func_wrap_concurrent(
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
