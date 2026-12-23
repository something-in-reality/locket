//! `wasi:http` between components: a request of `wasi:http/handler`, to the app that has its
//! hostname, on any host, and one of `wasi:http/client`, which `proxy` answers on the same host. The kernel sends
//! nothing to the internet itself.

use std::future::Future;
use std::sync::Weak;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream::BoxStream;
use http::header::HOST;
use http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use http_body_util::{BodyExt, Empty, StreamBody};
use schema::Name;
use schema::interface::http::HANDLER;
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

pub(crate) use exported::Client as Exported;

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

/// The value of a request's message, whose stream is the body.
#[derive(Serialize, Deserialize)]
struct RequestHead {
    #[serde(with = "http_serde::method")]
    method: Method,
    #[serde(with = "http_serde::uri")]
    uri: Uri,
    #[serde(with = "http_serde::header_map")]
    headers: HeaderMap,
}

/// The value of a response's message, whose stream is the body.
#[derive(Serialize, Deserialize)]
struct ResponseHead {
    #[serde(with = "http_serde::status_code")]
    status: StatusCode,
    #[serde(with = "http_serde::header_map")]
    headers: HeaderMap,
}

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

pub(crate) fn response_of(message: Message<Vec<u8>>) -> schema::Result<HttpResponse> {
    let head: ResponseHead = schema::decode(&message.value)?;
    let mut response = http::Response::new(body(message.streams));
    *response.status_mut() = head.status;
    *response.headers_mut() = head.headers;
    Ok(response)
}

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

/// Returns the request in `message`, with `Host` set to the authority of an absolute-form one that
/// lacks it, as HTTP/1.1 requires (RFC 9112 §3.2).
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

fn pipe(body: WasiBody) -> BoxStream<'static, schema::Result<Bytes>> {
    let chunks = body.into_data_stream();
    Box::pin(chunks.map(|chunk| chunk.map_err(|error| schema::Error::Retry(error.to_string()))))
}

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

pub(crate) fn status(status: StatusCode) -> HttpResponse {
    let mut response = http::Response::new(empty());
    *response.status_mut() = status;
    response
}

pub(crate) fn failed(error: &wasmtime::Error) -> HttpResponse {
    match error.downcast_ref::<wasmtime_wasi_http::ErrorResponse>() {
        Some(response) => status(response.status()),
        None => status(StatusCode::BAD_GATEWAY),
    }
}

fn empty() -> WasiBody {
    Empty::new().map_err(|never| match never {}).boxed_unsync()
}

pub(crate) fn unreachable(error: &schema::Error) -> ErrorCode {
    tracing::debug!("a request was not delivered: {error}");
    match error {
        schema::Error::Retry(_) => ErrorCode::DestinationUnavailable,
        schema::Error::Reject(_) => ErrorCode::DestinationNotFound,
    }
}

pub(crate) struct Client {
    pub(crate) inner: Weak<Inner>,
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
            let response = inner.fetch(&component, request).await?;
            let io: Box<dyn Future<Output = Result<(), Error>> + Send> = Box::new(async { Ok(()) });
            Ok((response, io))
        })
    }
}

/// Defines `wasi:http/handler`, whose `handle` takes the request out of the caller's table, sends it
/// to the app that has its hostname, and puts the response in the table: `destination-unavailable`
/// where the app may answer later, and `destination-not-found` where no app has the hostname.
pub(crate) fn add_to_linker(linker: &mut Linker<State>) -> wasmtime::Result<()> {
    linker.instance(&HANDLER)?.func_wrap_concurrent(
        "handle",
        |accessor: &Accessor<State>, (request,): (Resource<Request>,)| {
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
                    let inner = inner.upgrade().ok_or(Refused::Stopped)?;
                    inner.app(request).await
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

    type Headers = BTreeMap<String, Vec<Vec<u8>>>;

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
