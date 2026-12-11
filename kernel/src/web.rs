//! `wasi:http` beside a component's exported handler: its imported `wasi:http/handler`, routed
//! by authority to the component that serves the name ([`Router`]), and `wasi:http/client`, sent
//! only to the hosts its grant names ([`Client`]).
//!
//! Both imports are `wasmtime-wasi-http`'s own `send`, each through its own [`WasiHttpHooks`]:
//! `send_request` is where a request leaves the component. A request routed by name is a request
//! like any other: its head is the values of a [`Message`], and its body the message's stream.

use std::future::Future;
use std::sync::Arc;
use std::sync::Weak;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream::BoxStream;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use http_body_util::{BodyExt, Full, StreamBody};
use schema::Name;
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
        value: schema::encode(&head),
        streams: vec![pipe(body)],
    }
}

/// Returns the response `message` carries.
///
/// # Errors
///
/// Returns [`Error::InternalError`] where it carries none.
pub(crate) fn response_of(message: Message<Vec<u8>>) -> Result<HttpResponse, Error> {
    let invalid = |error: postcard::Error| Error::InternalError(Some(error.to_string()));
    let status: Status = schema::decode(&message.value).map_err(invalid)?;
    let mut response = http::Response::new(body(message.streams));
    *response.status_mut() = StatusCode::from_u16(status.status).unwrap_or(StatusCode::BAD_GATEWAY);
    *response.headers_mut() = header_map(status.headers);
    Ok(response)
}

/// Answers the request `message` carries with the exported `wasi:http/handler` of the instance
/// of `jobs`, where `admits` admits the name its authority states.
///
/// # Errors
///
/// Returns [`schema::Error::Reject`] where `message` carries no request, or one for a name
/// `admits` refuses.
pub(crate) async fn serve(
    jobs: &Jobs,
    message: Message<Vec<u8>>,
    admits: impl Fn(&str) -> bool,
) -> schema::Result<Message<Vec<u8>>> {
    let head: Head = schema::decode(&message.value)?;
    let mut request = http::Request::new(body(message.streams));
    *request.method_mut() = head
        .method
        .parse()
        .map_err(|_| schema::Error::Reject(format!("invalid method `{}`", head.method)))?;
    *request.uri_mut() = head
        .uri
        .parse()
        .map_err(|_| schema::Error::Reject(format!("invalid uri `{}`", head.uri)))?;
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
    let name = request.uri().host().map(str::to_owned).or_else(|| {
        let host = request.headers().get(http::header::HOST)?.to_str().ok()?;
        Some(host.split(':').next().unwrap_or(host).to_owned())
    });
    if !name.as_deref().is_some_and(&admits) {
        return Err(schema::Error::Reject(format!(
            "a request for `{}` is not admitted",
            name.unwrap_or_default()
        )));
    }
    let (parts, body) = jobs.http(request).await.into_parts();
    let status = Status {
        status: parts.status.as_u16(),
        headers: fields(&parts.headers),
    };
    Ok(Message {
        value: schema::encode(&status),
        streams: vec![pipe(body)],
    })
}

/// Returns the bytes of `body` as a pipe, which ends with the body's error where it has one.
fn pipe(body: WasiBody) -> BoxStream<'static, schema::Result<Bytes>> {
    let chunks = body.into_data_stream();
    Box::pin(chunks.map(|chunk| chunk.map_err(|error| schema::Error::Retry(error.to_string()))))
}

/// Returns the body of the first of `streams`, empty where there is none.
fn body(streams: Vec<BoxStream<'static, schema::Result<Bytes>>>) -> WasiBody {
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

/// Returns the `wasi:http` error of a request the kernel could not deliver.
pub(crate) fn unreachable(error: schema::Error) -> Error {
    match error {
        schema::Error::Retry(reason) => {
            tracing::debug!("routing failed: {reason}");
            Error::DestinationUnavailable
        }
        schema::Error::Reject(reason) => {
            tracing::debug!("routing refused: {reason}");
            Error::DestinationNotFound
        }
    }
}

/// The hooks of a component's imported `wasi:http/handler`: a request goes to the component
/// that serves the name its authority states.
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

/// Makes the hooks the kernel sends each request to the internet through: a component's
/// `wasi:http/client` request its grant admits, and `object`'s.
pub(crate) type Internet = Arc<dyn Fn() -> Box<dyn WasiHttpHooks> + Send + Sync>;

/// Returns the kernel's own [`Internet`]: [`Sender`], to the internet's hosts.
pub(crate) fn internet() -> Internet {
    Arc::new(|| Box::new(Sender))
}

/// The hooks of a request to the internet's hosts: [`send`](crate::send::send).
struct Sender;

impl WasiHttpHooks for Sender {
    fn send_request(
        &mut self,
        request: HttpRequest,
        options: Option<RequestOptions>,
        _: Box<dyn Future<Output = Result<(), Error>> + Send>,
    ) -> Sent {
        Box::new(async move {
            let (response, io) = crate::send::send(request, options).await?;
            let io: Box<dyn Future<Output = Result<(), Error>> + Send> = Box::new(io);
            Ok((response.map(|body| body.boxed_unsync()), io))
        })
    }
}

/// Sends `request` through `internet`, and returns the response; the request's I/O is driven by
/// a task of its own until it ends.
///
/// # Errors
///
/// Returns the hooks' error where the request is not answered.
pub(crate) async fn send(internet: &Internet, request: HttpRequest) -> Result<HttpResponse, Error> {
    let sent = internet().send_request(request, None, Box::new(async { Ok(()) }));
    let (response, io) = Box::into_pin(sent).await?;
    tokio::spawn(async move {
        if let Err(error) = Box::into_pin(io).await {
            tracing::debug!("a request's I/O failed: {error}");
        }
    });
    Ok(response)
}

/// The hooks of a component's `wasi:http/client`: a request goes where its grant names the
/// request's host, through the kernel's [`Internet`], and is denied otherwise.
pub(crate) struct Client {
    pub(crate) hosts: Vec<String>,
    /// The hooks a request is sent through.
    pub(crate) internet: Box<dyn WasiHttpHooks>,
}

impl WasiHttpHooks for Client {
    fn send_request(
        &mut self,
        request: HttpRequest,
        options: Option<RequestOptions>,
        sent: Box<dyn Future<Output = Result<(), Error>> + Send>,
    ) -> Sent {
        let granted = request
            .uri()
            .host()
            .is_some_and(|host| self.hosts.iter().any(|granted| granted == host));
        if !granted {
            return Box::new(async { Err(Error::HttpRequestDenied) });
        }
        self.internet.send_request(request, options, sent)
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
