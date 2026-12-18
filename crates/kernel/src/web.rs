//! `wasi:http` as the linker carries it. `locket:kernel/apps`, which the kernel serves to the
//! components of its own host, sends a request to the exported `wasi:http/handler` of the app it
//! names ([`add_to_linker`]), on any host: the request crosses kernels as a [`Message`], its head
//! the message's values and its body the message's stream. A component's imported
//! `wasi:http/client` is admitted by its `http` grant ([`grants`]) and handled by the exporter of
//! `wasi:http/client` on the same kernel, `edge`, which reaches the internet ([`Client`]). The
//! kernel sends nothing to the internet itself.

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
use serde::{Deserialize, Serialize};
use wasmtime::component::{Accessor, Linker, Resource};
use wasmtime_wasi_http::p3::bindings::http::types::{ErrorCode, Request, Response};
use wasmtime_wasi_http::{Error, RequestOptions, WasiBody, WasiHttpHooks, WasiHttpView};

use crate::Message;
use crate::inner::Inner;
use crate::instance::Jobs;
use crate::state::State;

/// A `wasi:http` request as the kernel forwards it.
pub(crate) type HttpRequest = http::Request<WasiBody>;

/// A `wasi:http` response as the kernel returns it.
pub(crate) type HttpResponse = http::Response<WasiBody>;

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

/// The head of a request, sent as its message's values.
#[derive(Debug, Serialize, Deserialize)]
struct Head {
    method: String,
    uri: String,
    headers: Vec<(String, Vec<u8>)>,
}

/// The head of a response, sent as its message's values.
#[derive(Debug, Serialize, Deserialize)]
struct Status {
    status: u16,
    headers: Vec<(String, Vec<u8>)>,
}

/// Returns `request` as a message, with its head as the values and its body as the stream.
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

/// Returns the response contained in `message`.
///
/// # Errors
///
/// Returns [`schema::Error::Reject`] if `message` does not contain a response.
pub(crate) fn response_of(message: Message<Vec<u8>>) -> schema::Result<HttpResponse> {
    let status: Status = schema::decode(&message.value)?;
    let mut response = http::Response::new(body(message.streams));
    *response.status_mut() = StatusCode::from_u16(status.status).unwrap_or(StatusCode::BAD_GATEWAY);
    *response.headers_mut() = header_map(status.headers);
    Ok(response)
}

/// Handles the request contained in `message` with the exported `wasi:http/handler` of the
/// instance of `jobs`, and returns the response.
///
/// # Errors
///
/// Returns [`schema::Error::Reject`] if `message` does not contain a request.
pub(crate) async fn serve(
    jobs: &Jobs,
    message: Message<Vec<u8>>,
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

/// Returns the bytes of `body` as a pipe, which ends with the body's error if there is one.
fn pipe(body: WasiBody) -> BoxStream<'static, schema::Result<Bytes>> {
    let chunks = body.into_data_stream();
    Box::pin(chunks.map(|chunk| chunk.map_err(|error| schema::Error::Retry(error.to_string()))))
}

/// Returns a body made from the first of `streams`, or an empty body if there is none.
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

/// Returns the `wasi:http` error of `locket:kernel/apps` for a request the kernel could not
/// deliver: `destination-unavailable` where it may be sent again later, and
/// `destination-not-found` otherwise.
fn unreached(error: &schema::Error) -> ErrorCode {
    tracing::debug!("a request to an app failed: {error}");
    match error {
        schema::Error::Retry(_) => ErrorCode::DestinationUnavailable,
        schema::Error::Reject(_) => ErrorCode::DestinationNotFound,
    }
}

/// Returns the `wasi:http` error for a request the kernel could not deliver.
pub(crate) fn unreachable(error: schema::Error) -> Error {
    match error {
        schema::Error::Retry(reason) => {
            tracing::debug!("routing failed: {reason}");
            Error::DestinationUnavailable
        }
        schema::Error::Reject(reason) => {
            tracing::debug!("routing rejected: {reason}");
            Error::DestinationNotFound
        }
    }
}

/// What `locket:kernel/apps` reaches of a component's kernel.
pub(crate) struct Apps {
    pub(crate) inner: Weak<Inner>,
    /// The calling component.
    pub(crate) component: Name,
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

/// The hooks of a component's imported `wasi:http/client`. A request that the component's `http`
/// grant allows ([`grants`]) is handled by the exporter of `wasi:http/client` on this kernel; any
/// other is denied.
pub(crate) struct Client {
    /// The authorities listed in the component's `http` grant.
    pub(crate) granted: Vec<Authority>,
    pub(crate) inner: Weak<Inner>,
}

impl WasiHttpHooks for Client {
    fn send_request(
        &mut self,
        request: HttpRequest,
        _: Option<RequestOptions>,
        _: Box<dyn Future<Output = Result<(), Error>> + Send>,
    ) -> Sent {
        if !grants(&self.granted, request.uri()) {
            return Box::new(async { Err(Error::HttpRequestDenied) });
        }
        let inner = self.inner.clone();
        Box::new(async move {
            let inner = inner.upgrade().ok_or(Error::DestinationUnavailable)?;
            let response = inner.fetch(request).await?;
            let io: Box<dyn Future<Output = Result<(), Error>> + Send> = Box::new(async { Ok(()) });
            Ok((response, io))
        })
    }
}

/// Defines `locket:kernel/apps` in `linker`. Its `handle` takes the request out of the caller's
/// table, sends it to the app it names ([`Inner::app`]), and puts the app's response in the table;
/// a request the kernel cannot deliver is answered with the error of [`unreached`].
///
/// # Errors
///
/// Returns wasmtime's error if the interface is already defined.
pub(crate) fn add_to_linker(linker: &mut Linker<State>) -> wasmtime::Result<()> {
    linker.instance(APPS)?.func_wrap_concurrent(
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
                let delivered = match inner.upgrade() {
                    Some(inner) => inner.app(&app, request).await,
                    None => Err(schema::Error::Retry("kernel stopped".into())),
                };
                let response = match delivered {
                    Ok(response) => Ok(accessor.with(
                        |mut store| -> wasmtime::Result<Resource<Response>> {
                            let state = store.get();
                            let (response, _) = Response::from_http(state.http().hooks, response);
                            Ok(state.table.push(response)?)
                        },
                    )?),
                    Err(error) => Err(unreached(&error)),
                };
                Ok((response,))
            })
        },
    )
}

#[cfg(test)]
mod tests {
    use http::Uri;
    use http::uri::Authority;

    use super::grants;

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
