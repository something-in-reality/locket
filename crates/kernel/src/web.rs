//! `wasi:http` as the linker carries it. `locket:kernel/apps`, which the kernel serves to the
//! components of its own host, sends a request to the exported `wasi:http/handler` of the app it
//! names ([`add_to_linker`]), on any host: the request crosses kernels as a [`Message`], its head
//! the message's values and its body the message's stream. A request of a component's imported
//! `wasi:http/client` ([`Client`]) is handled by the component that answers it on the same kernel,
//! `edge`, which reaches the internet. The kernel sends nothing to the internet itself.

use std::future::Future;
use std::sync::Weak;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream::BoxStream;
use http::header::HOST;
use http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use http_body_util::{BodyExt, Empty, StreamBody};
use schema::Name;
use schema::interface::kernel::APPS;
use serde::{Deserialize, Serialize};
use wasmtime::component::{Accessor, Linker, Resource};
use wasmtime_wasi_http::p3::bindings::http::types::{ErrorCode, Request, Response};
use wasmtime_wasi_http::{Error, RequestOptions, WasiBody, WasiHttpHooks, WasiHttpView};

use crate::Message;
use crate::inner::Inner;
use crate::instance::Jobs;
use crate::refused::Refused;
use crate::state::State;

/// A `wasi:http` request as the kernel forwards it.
pub type HttpRequest = http::Request<WasiBody>;

/// A `wasi:http` response as the kernel returns it.
pub type HttpResponse = http::Response<WasiBody>;

mod exported {
    wasmtime::component::bindgen!({
        path: ["../locket/wit"],
        inline: "
            package local:client;

            world client {
                export wasi:http/client@0.3.2;
            }
        ",
        exports: { default: async | store },
        with: {
            "wasi:http/types": wasmtime_wasi_http::p3::bindings::http::types,
        },
    });
}

/// The bindings of an instance's exported `wasi:http/client`.
pub(crate) use exported::Client as Exported;

/// The return type of `send_request`: the response and the future of its I/O.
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

/// The head of a request: the values of its message.
#[derive(Serialize, Deserialize)]
struct RequestHead {
    #[serde(with = "http_serde::method")]
    method: Method,
    #[serde(with = "http_serde::uri")]
    uri: Uri,
    #[serde(with = "http_serde::header_map")]
    headers: HeaderMap,
}

/// The head of a response: the values of its message.
#[derive(Serialize, Deserialize)]
struct ResponseHead {
    #[serde(with = "http_serde::status_code")]
    status: StatusCode,
    #[serde(with = "http_serde::header_map")]
    headers: HeaderMap,
}

/// Returns `request` as a message, with its head as the values and its body as the stream.
pub(crate) fn message_of(request: HttpRequest) -> Message<Vec<u8>> {
    let (parts, body) = request.into_parts();
    let head = RequestHead {
        method: parts.method,
        uri: parts.uri,
        headers: parts.headers,
    };
    Message {
        value: schema::encode(&head),
        streams: vec![pipe(body)],
    }
}

/// Returns the response contained in `message`.
///
/// # Errors
///
/// Returns [`schema::Error::Reject`] if `message` does not contain a response.
pub(crate) fn response_of(message: Message<Vec<u8>>) -> schema::Result<HttpResponse> {
    let head: ResponseHead = schema::decode(&message.value)?;
    let mut response = http::Response::new(body(message.streams));
    *response.status_mut() = head.status;
    *response.headers_mut() = head.headers;
    Ok(response)
}

/// Handles the request contained in `message` with the exported `wasi:http/handler` of the
/// instance of `jobs`, and returns the response.
///
/// # Errors
///
/// Returns the errors of [`request_of`].
pub(crate) async fn serve(
    jobs: &Jobs,
    message: Message<Vec<u8>>,
) -> schema::Result<Message<Vec<u8>>> {
    let (parts, body) = jobs.http(request_of(message)?).await.into_parts();
    let head = ResponseHead {
        status: parts.status,
        headers: parts.headers,
    };
    Ok(Message {
        value: schema::encode(&head),
        streams: vec![pipe(body)],
    })
}

/// Returns the request contained in `message`, with `Host` set to the authority of an
/// absolute-form request that lacks it, as HTTP/1.1 requires (RFC 9112 §3.2).
///
/// # Errors
///
/// Returns [`schema::Error::Reject`] if `message` does not contain a request, or its headers have no
/// room for its `Host`.
fn request_of(message: Message<Vec<u8>>) -> schema::Result<HttpRequest> {
    let mut head: RequestHead = schema::decode(&message.value)?;
    if let Some(authority) = head.uri.authority()
        && !head.headers.contains_key(HOST)
        && let Ok(host) = HeaderValue::from_str(authority.as_str())
    {
        let inserted = head.headers.try_insert(HOST, host);
        inserted.map_err(|error| schema::Error::Reject(error.to_string()))?;
    }
    let mut request = http::Request::new(body(message.streams));
    *request.method_mut() = head.method;
    *request.uri_mut() = head.uri;
    *request.headers_mut() = head.headers;
    Ok(request)
}

/// Returns the bytes of `body` as a pipe, which ends with the body's error if there is one.
fn pipe(body: WasiBody) -> BoxStream<'static, schema::Result<Bytes>> {
    let chunks = body.into_data_stream();
    Box::pin(chunks.map(|chunk| chunk.map_err(|error| schema::Error::Retry(error.to_string()))))
}

/// Returns a body read from the first of `streams`, or an empty body if there is none.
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

/// Returns a response of `status` with no body.
pub(crate) fn status(status: StatusCode) -> HttpResponse {
    let mut response = http::Response::new(empty());
    *response.status_mut() = status;
    response
}

/// Returns the response to a request on which a component's handler failed: the status in the
/// error if it has one, and `502 Bad Gateway` otherwise.
pub(crate) fn failed(error: &wasmtime::Error) -> HttpResponse {
    match error.downcast_ref::<wasmtime_wasi_http::ErrorResponse>() {
        Some(response) => status(response.status()),
        None => status(StatusCode::BAD_GATEWAY),
    }
}

/// Returns an empty body.
fn empty() -> WasiBody {
    Empty::new().map_err(|never| match never {}).boxed_unsync()
}

/// Returns the `wasi:http` error of a request the kernel could not deliver:
/// `destination-unavailable` where it may be sent again later, and `destination-not-found`
/// otherwise.
pub(crate) fn unreachable(error: &schema::Error) -> ErrorCode {
    tracing::debug!("a request was not delivered: {error}");
    match error {
        schema::Error::Retry(_) => ErrorCode::DestinationUnavailable,
        schema::Error::Reject(_) => ErrorCode::DestinationNotFound,
    }
}

/// The hooks of a component's imported `wasi:http/client`. Each request is sent as the component
/// ([`Inner::fetch`]): to the component that answers the import on this kernel, `edge`.
pub(crate) struct Client {
    pub(crate) inner: Weak<Inner>,
    /// The importing component.
    pub(crate) component: Name,
}

impl WasiHttpHooks for Client {
    fn send_request(
        &mut self,
        request: HttpRequest,
        _: Option<RequestOptions>,
        _: Box<dyn Future<Output = Result<(), Error>> + Send>,
    ) -> Sent {
        let (inner, component) = (self.inner.clone(), self.component.clone());
        Box::new(async move {
            let inner = inner.upgrade().ok_or(Error::DestinationUnavailable)?;
            let asked = (request.method().clone(), request.uri().clone());
            let mut response = inner.fetch(&component, request).await?;
            if let Some(reads) = &inner.reads {
                response = reads.seen(&component, asked, response).await?;
            }
            let io: Box<dyn Future<Output = Result<(), Error>> + Send> = Box::new(async { Ok(()) });
            Ok((response, io))
        })
    }
}

/// Defines `locket:kernel/apps` in `linker`. Its `handle` takes the request out of the caller's
/// table, sends it to the app it names ([`Inner::app`]), and puts the app's response in the table.
/// A request that the kernel cannot deliver is answered with the error of [`unreachable`].
///
/// # Errors
///
/// Returns wasmtime's error if the interface is already defined.
pub(crate) fn add_to_linker(linker: &mut Linker<State>) -> wasmtime::Result<()> {
    linker.instance(&APPS)?.func_wrap_concurrent(
        "handle",
        |accessor: &Accessor<State>, (app, request): (String, Resource<Request>)| {
            Box::pin(async move {
                let taken = accessor.with(
                    |mut store| -> wasmtime::Result<Result<HttpRequest, ErrorCode>> {
                        let request = store.get().table.delete(request)?;
                        let done = async { Ok(()) };
                        let getter = <State as WasiHttpView>::http;
                        Ok(
                            match request.into_http_with_getter(&mut store, done, getter) {
                                Ok((request, _)) => Ok(request),
                                Err(error) => Err(error.downcast()?),
                            },
                        )
                    },
                )?;
                let request = match taken {
                    Ok(request) => request,
                    Err(code) => return Ok((Err(code),)),
                };
                let inner = accessor.with(|mut store| store.get().client.inner.clone());
                let delivered = async {
                    let app: Name = app.parse()?;
                    let inner = inner.upgrade().ok_or(Refused::Stopped)?;
                    inner.app(&app, request).await
                };
                let delivered = delivered.await;
                let response = match delivered {
                    Ok(response) => Ok(accessor.with(
                        |mut store| -> wasmtime::Result<Resource<Response>> {
                            let state = store.get();
                            let (response, _) = Response::from_http(state.http().hooks, response);
                            Ok(state.table.push(response)?)
                        },
                    )?),
                    Err(error) => Err(unreachable(&error)),
                };
                Ok((response,))
            })
        },
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{message_of, request_of};
    use crate::Message;

    /// The headers of a message: the values of each name.
    type Headers = BTreeMap<String, Vec<Vec<u8>>>;

    /// Returns the message of a `GET` of `http://example.org/` with `headers`.
    fn message(headers: &Headers) -> Message {
        Message::from(schema::encode(&("GET", "http://example.org/", headers)))
    }

    #[test]
    fn a_request_is_carried_as_its_method_uri_and_the_values_of_each_header_and_gains_a_host() {
        let accept = ("accept".to_owned(), vec![b"a".to_vec(), b"\xff".to_vec()]);
        let mut headers = Headers::from([accept]);
        let request = request_of(message(&headers)).expect("a request");
        headers.insert("host".to_owned(), vec![b"example.org".to_vec()]);
        assert_eq!(message_of(request).value, message(&headers).value);
    }

    #[test]
    fn a_head_that_is_no_requests_is_refused() {
        let headers = |name: &str, value: &[u8]| Headers::from([(name.into(), vec![value.into()])]);
        let many = (0..1 << 16).map(|field| (format!("x-{field}"), vec![b"v".to_vec()]));
        for headers in [headers("a b", b"v"), headers("a", b"\n"), many.collect()] {
            let request = request_of(message(&headers));
            assert!(matches!(request, Err(schema::Error::Reject(_))));
        }
    }
}
