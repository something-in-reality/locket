//! `wasi:http` as the linker carries it. `locket:kernel/apps`, which the kernel serves to the
//! components of its own host, sends a request to the exported `wasi:http/handler` of the app it
//! names ([`add_to_linker`]), on any host: the request crosses kernels as a [`Message`], its head
//! the message's values and its body the message's stream. A request of a component's imported
//! `wasi:http/client` ([`Client`]), or of a native component ([`Handle::fetch`]), is admitted by
//! the sender's `http` grant ([`grants`]) and handled by the target of its route on the same
//! kernel, `edge`, which reaches the internet. The kernel sends nothing to the internet itself.
//!
//! [`Handle::fetch`]: crate::Handle::fetch

use std::future::Future;
use std::sync::Weak;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream::BoxStream;
use http::uri::{Authority, Scheme};
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri};
use http_body_util::{BodyExt, Full, StreamBody};
use schema::Name;
use schema::interface::kernel::APPS;
use schema::wire::{HttpRequestHead, HttpResponseHead};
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

/// Returns `request` as a message, with its head as the values and its body as the stream.
pub(crate) fn message_of(request: HttpRequest) -> Message<Vec<u8>> {
    let (parts, body) = request.into_parts();
    let head = HttpRequestHead {
        method: parts.method.to_string(),
        uri: parts.uri.to_string(),
        headers: fields(&parts.headers),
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
/// Returns [`schema::Error::Reject`] if `message` does not contain a response, or its head more
/// fields than a header map holds.
pub(crate) fn response_of(message: Message<Vec<u8>>) -> schema::Result<HttpResponse> {
    let status: HttpResponseHead = schema::decode(&message.value)?;
    let mut response = http::Response::new(body(message.streams));
    *response.status_mut() = StatusCode::from_u16(status.status).unwrap_or(StatusCode::BAD_GATEWAY);
    *response.headers_mut() = header_map(status.headers)?;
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
    let status = HttpResponseHead {
        status: parts.status.as_u16(),
        headers: fields(&parts.headers),
    };
    Ok(Message {
        value: schema::encode(&status),
        streams: vec![pipe(body)],
    })
}

/// Returns the request contained in `message`, with `Host` set to the authority of an
/// absolute-form request that lacks it, as HTTP/1.1 requires (RFC 9112 §3.2).
///
/// # Errors
///
/// Returns [`schema::Error::Reject`] if `message` does not contain a request, or its head, with
/// its `Host`, more fields than a header map holds.
fn request_of(message: Message<Vec<u8>>) -> schema::Result<HttpRequest> {
    let head: HttpRequestHead = schema::decode(&message.value)?;
    let mut request = http::Request::new(body(message.streams));
    *request.method_mut() = head
        .method
        .parse()
        .map_err(|_| schema::Error::Reject(format!("invalid method `{}`", head.method)))?;
    *request.uri_mut() = head
        .uri
        .parse()
        .map_err(|_| schema::Error::Reject(format!("invalid uri `{}`", head.uri)))?;
    *request.headers_mut() = header_map(head.headers)?;
    let authority = request
        .uri()
        .authority()
        .map(|authority| authority.as_str());
    if let Some(Ok(host)) = authority.map(HeaderValue::from_str)
        && !request.headers().contains_key(http::header::HOST)
    {
        let headers = request.headers_mut();
        headers
            .try_insert(http::header::HOST, host)
            .map_err(too_many)?;
    }
    Ok(request)
}

/// Returns the error of a head of more fields than a header map holds.
fn too_many(_: http::header::MaxSizeReached) -> schema::Error {
    schema::Error::Reject("too many header fields".to_owned())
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

/// Returns the fields of `headers`, in order.
fn fields(headers: &HeaderMap) -> Vec<(String, Vec<u8>)> {
    headers
        .iter()
        .map(|(name, value)| (name.as_str().to_owned(), value.as_bytes().to_vec()))
        .collect()
}

/// Returns the headers in `fields`, skipping any field that is not a valid header.
///
/// # Errors
///
/// Returns [`schema::Error::Reject`] if the fields are more than a header map holds.
fn header_map(fields: Vec<(String, Vec<u8>)>) -> schema::Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    for (name, value) in fields {
        let (Ok(name), Ok(value)) = (HeaderName::try_from(name), HeaderValue::try_from(value))
        else {
            continue;
        };
        headers.try_append(name, value).map_err(too_many)?;
    }
    Ok(headers)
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
    Full::new(Bytes::new())
        .map_err(|never| match never {})
        .boxed_unsync()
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

/// What `locket:kernel/apps` reaches of a component's kernel.
pub(crate) struct Apps {
    pub(crate) inner: Weak<Inner>,
}

/// Returns whether `granted`, the authorities listed in an `http` grant, allow a request to
/// `uri`: its scheme must be `https`, and its host and port must match one of the authorities,
/// with port 443 used for either side that specifies no port.
pub(crate) fn grants(granted: &[Authority], uri: &Uri) -> bool {
    let port = |authority: &Authority| authority.port_u16().unwrap_or(443);
    let Some(requested) = uri.authority() else {
        return false;
    };
    uri.scheme() == Some(&Scheme::HTTPS)
        && granted.iter().any(|granted| {
            granted.host().eq_ignore_ascii_case(requested.host())
                && port(granted) == port(requested)
        })
}

/// The hooks of a component's imported `wasi:http/client`. Each request is sent as the component
/// ([`Inner::fetch`]): to its route's target on this kernel, `edge`, if its `http` grant admits it
/// ([`grants`]).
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
/// table, sends it to the app it names ([`Inner::app`]), and puts the app's response in the table;
/// a request the kernel cannot deliver is answered with the error of [`unreachable`].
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
                let inner = accessor.with(|mut store| store.get().apps.inner.clone());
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
    use http::uri::Authority;
    use http::{HeaderMap, HeaderName, HeaderValue, Uri};
    use schema::wire::HttpRequestHead;

    use super::{grants, header_map, request_of};

    /// Returns `count` header fields of distinct names.
    fn fields(count: usize) -> Vec<(String, Vec<u8>)> {
        (0..count)
            .map(|field| (format!("x-{field}"), b"v".to_vec()))
            .collect()
    }

    #[test]
    fn a_head_of_more_fields_than_a_header_map_holds_is_refused() {
        let mut full = HeaderMap::new();
        let held = fields(usize::from(u16::MAX))
            .into_iter()
            .take_while(|(name, value)| {
                let name = HeaderName::try_from(name.as_str()).expect("a name");
                let value = HeaderValue::from_bytes(value).expect("a value");
                full.try_append(name, value).is_ok()
            })
            .count();
        let over = header_map(fields(held + 1));
        assert!(matches!(over, Err(schema::Error::Reject(_))));
        // The kernel sets `Host` from an absolute-form request's authority: one field more.
        let head = HttpRequestHead {
            method: "GET".to_owned(),
            uri: "http://example.org/".to_owned(),
            headers: fields(held),
        };
        let request = request_of(crate::Message::from(schema::encode(&head)));
        assert!(matches!(request, Err(schema::Error::Reject(_))));
    }

    #[test]
    fn an_http_grant_reaches_its_authority_over_https_alone() {
        let granted = [
            Authority::from_static("api.github.com"),
            Authority::from_static("registry.example.org:8443"),
            Authority::from_static("[::1]:9000"),
        ];
        let table = [
            ("https://api.github.com/orgs", true),
            ("https://API.GitHub.com/orgs", true),
            ("https://api.github.com:443/orgs", true),
            ("https://registry.example.org:8443/v2/", true),
            ("https://[::1]:9000/", true),
            ("http://api.github.com/orgs", false),
            ("http://api.github.com:443/orgs", false),
            ("https://api.github.com:8443/orgs", false),
            ("https://registry.example.org/v2/", false),
            ("http://registry.example.org:8443/v2/", false),
            ("https://[::1]/", false),
            ("https://api.cloudflare.com/client/v4/", false),
        ];
        for (uri, expected) in table {
            let uri: Uri = uri.parse().expect("a URI");
            assert_eq!(grants(&granted, &uri), expected, "{uri}");
        }
    }
}
