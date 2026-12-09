//! `wasi:http` beside a component's exported handler: its imported `wasi:http/handler`, routed
//! by authority to the component that serves the name ([`Router`]), and `wasi:http/client`, sent
//! only to the hosts its grant names ([`Client`]).
//!
//! Both imports are `wasmtime-wasi-http`'s own `send`, each through its own [`WasiHttpHooks`]:
//! `send_request` is where a request leaves the component. A request routed by name is a request
//! like any other: its head is the values of a [`Message`], and its body the message's stream.

#[cfg(feature = "test-utils")]
use std::collections::BTreeMap;
use std::future::Future;
#[cfg(feature = "test-utils")]
use std::sync::Arc;
use std::sync::Weak;

use bytes::Bytes;
use futures::StreamExt as _;
#[cfg(feature = "test-utils")]
use futures::future::BoxFuture;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use http_body_util::{BodyExt, Full, StreamBody};
use locket::{Name, Principal};
use serde::{Deserialize, Serialize};
use wasmtime::component::{Accessor, Linker, Resource};
use wasmtime_wasi_http::p3::bindings::http::client::HostWithStore as _;
use wasmtime_wasi_http::p3::bindings::http::types::{ErrorCode, Request, Response};
use wasmtime_wasi_http::{Error, RequestOptions, WasiBody, WasiHttp, WasiHttpHooks};

use crate::Message;
use crate::inner::Inner;
use crate::instance::Jobs;
use crate::state::State;

/// A `wasi:http` request as the kernel hands it on.
pub(crate) type HttpRequest = http::Request<WasiBody>;

/// A `wasi:http` response as the kernel hands it back.
pub(crate) type HttpResponse = http::Response<WasiBody>;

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

/// The head of a request, as its message's values.
#[derive(Debug, Serialize, Deserialize)]
struct Head {
    method: String,
    uri: String,
    headers: Vec<(String, Vec<u8>)>,
}

/// The head of a response, as its message's values.
#[derive(Debug, Serialize, Deserialize)]
struct Status {
    status: u16,
    headers: Vec<(String, Vec<u8>)>,
}

/// Returns `request` as a message: its head as the values, its body as the stream.
pub(crate) fn message_of(request: HttpRequest) -> Message<Vec<u8>> {
    let (parts, body) = request.into_parts();
    let head = Head {
        method: parts.method.to_string(),
        uri: parts.uri.to_string(),
        headers: fields(&parts.headers),
    };
    Message {
        value: locket::encode(&head),
        streams: vec![pipe(body)],
    }
}

/// Returns the response `message` carries.
///
/// # Errors
///
/// Returns [`Error::InternalError`] where it carries none.
pub(crate) fn response_of(message: Message<Vec<u8>>) -> Result<HttpResponse, Error> {
    let invalid = |error: locket::Error| Error::InternalError(Some(error.to_string()));
    let status: Status = locket::decode(&message.value).map_err(invalid)?;
    let mut response = http::Response::new(body(message.streams));
    *response.status_mut() = StatusCode::from_u16(status.status).unwrap_or(StatusCode::BAD_GATEWAY);
    *response.headers_mut() = header_map(status.headers);
    Ok(response)
}

/// Answers the request `message` carries with the exported `wasi:http/handler` of the instance
/// of `jobs`.
///
/// # Errors
///
/// Returns [`locket::Error::Reject`] where `message` carries no request.
pub(crate) async fn serve(
    jobs: &Jobs,
    message: Message<Vec<u8>>,
) -> locket::Result<Message<Vec<u8>>> {
    let head: Head = locket::decode(&message.value)?;
    let mut request = http::Request::new(body(message.streams));
    *request.method_mut() = head
        .method
        .parse()
        .map_err(|_| locket::Error::Reject(format!("invalid method `{}`", head.method)))?;
    *request.uri_mut() = head
        .uri
        .parse()
        .map_err(|_| locket::Error::Reject(format!("invalid uri `{}`", head.uri)))?;
    *request.headers_mut() = header_map(head.headers);
    // Sets `Host` to the authority of an absolute-form request that lacks it, as HTTP/1.1
    // requires (RFC 9112 §3.2).
    let authority = request
        .uri()
        .authority()
        .map(|authority| authority.as_str());
    if let Some(Ok(host)) = authority.map(HeaderValue::from_str)
        && !request.headers().contains_key(http::header::HOST)
    {
        request.headers_mut().insert(http::header::HOST, host);
    }
    let (parts, body) = jobs.http(request).await.into_parts();
    let status = Status {
        status: parts.status.as_u16(),
        headers: fields(&parts.headers),
    };
    Ok(Message {
        value: locket::encode(&status),
        streams: vec![pipe(body)],
    })
}

/// Returns the bytes of `body` as a pipe, which ends with the body's error where it has one.
fn pipe(body: WasiBody) -> crate::Pipe {
    let chunks = body.into_data_stream();
    Box::pin(chunks.map(|chunk| chunk.map_err(|error| locket::Error::Retry(error.to_string()))))
}

/// Returns the body of the first of `streams`, empty where there is none.
fn body(streams: Vec<crate::Pipe>) -> WasiBody {
    let Some(pipe) = streams.into_iter().next() else {
        return empty();
    };
    let frames = pipe.map(|chunk| {
        chunk
            .map(http_body::Frame::data)
            .map_err(|error| Error::InternalError(Some(error.to_string())))
    });
    StreamBody::new(frames).boxed_unsync()
}

/// Returns the fields of `headers`, in order.
fn fields(headers: &HeaderMap) -> Vec<(String, Vec<u8>)> {
    headers
        .iter()
        .map(|(name, value)| (name.as_str().to_owned(), value.as_bytes().to_vec()))
        .collect()
}

/// Returns the headers of `fields`, without those that are no header.
fn header_map(fields: Vec<(String, Vec<u8>)>) -> HeaderMap {
    let header = |(name, value): (String, Vec<u8>)| {
        Some((
            HeaderName::try_from(name).ok()?,
            HeaderValue::try_from(value).ok()?,
        ))
    };
    fields.into_iter().filter_map(header).collect()
}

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
fn empty() -> WasiBody {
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
    if let Ok(value) = HeaderValue::try_from(principal.to_string()) {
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
    pub(crate) component: Name,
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

/// A stand-in for a vendor's host in a test: from a request, whose body is read whole, the
/// response.
#[cfg(feature = "test-utils")]
pub type Vendor =
    Arc<dyn Fn(http::Request<Bytes>) -> BoxFuture<'static, http::Response<Bytes>> + Send + Sync>;

/// The hooks of a component's `wasi:http/client`: a request goes to the internet where its grant
/// names the request's host, and is denied otherwise. Where the kernel stands in for the
/// internet, it goes to the stand-in for its host, and is refused where there is none.
pub(crate) struct Client {
    pub(crate) hosts: Vec<String>,
    #[cfg(feature = "test-utils")]
    pub(crate) vendors: Option<Arc<BTreeMap<String, Vendor>>>,
}

impl WasiHttpHooks for Client {
    fn send_request(
        &mut self,
        request: HttpRequest,
        options: Option<RequestOptions>,
        _: Box<dyn Future<Output = Result<(), Error>> + Send>,
    ) -> Sent {
        let host = request.uri().host().map(str::to_owned);
        let granted = host
            .as_ref()
            .is_some_and(|host| self.hosts.iter().any(|granted| granted == host));
        #[cfg(feature = "test-utils")]
        let vendors = self.vendors.clone();
        Box::new(async move {
            if !granted {
                return Err(Error::HttpRequestDenied);
            }
            #[cfg(feature = "test-utils")]
            if let Some(vendors) = vendors {
                let vendor = host.and_then(|host| vendors.get(&host).cloned());
                let vendor = vendor.ok_or(Error::DestinationNotFound)?;
                let (parts, body) = request.into_parts();
                let body = body.collect().await?.to_bytes();
                let response = vendor(http::Request::from_parts(parts, body)).await;
                let response = response.map(|body| Full::new(body).map_err(|never| match never {}));
                let io: Box<dyn Future<Output = Result<(), Error>> + Send> =
                    Box::new(async { Ok(()) });
                return Ok((response.map(BodyExt::boxed_unsync), io));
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
