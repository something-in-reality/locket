//! The parts of `wasi:http` other than a component's exported handler: the imported
//! `wasi:http/handler`, routed by authority to the component that serves the name ([`Router`]),
//! and `wasi:http/client`, which sends only to the hosts listed in the grant ([`Client`]).
//!
//! Both imports use `wasmtime-wasi-http`'s own `send`, each with its own [`WasiHttpHooks`].
//! `send_request` is where a request leaves the component. A request routed by name is handled
//! like any other request: its head is the values of a [`Message`], and its body is the message's
//! stream.
//!
//! A request to the internet, from a component or from `object`, goes through the kernel's
//! [`Internet`]. Its host is resolved once, and the request is sent to an address that the host
//! [`reaches`].

use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::Weak;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use http::uri::{Authority, Scheme};
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri};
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

/// A `wasi:http` request as the kernel forwards it.
pub type HttpRequest = http::Request<WasiBody>;

/// A `wasi:http` response as the kernel returns it.
pub type HttpResponse = http::Response<WasiBody>;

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
/// Returns [`Error::InternalError`] if `message` does not contain a response.
pub(crate) fn response_of(message: Message<Vec<u8>>) -> Result<HttpResponse, Error> {
    let invalid = |error: postcard::Error| Error::InternalError(Some(error.to_string()));
    let status: Status = schema::decode(&message.value).map_err(invalid)?;
    let mut response = http::Response::new(body(message.streams));
    *response.status_mut() = StatusCode::from_u16(status.status).unwrap_or(StatusCode::BAD_GATEWAY);
    *response.headers_mut() = header_map(status.headers);
    Ok(response)
}

/// Handles the request contained in `message` with the exported `wasi:http/handler` of the
/// instance of `jobs`, if `admits` returns true for the name in its authority, and returns the
/// response.
///
/// # Errors
///
/// Returns [`schema::Error::Reject`] if `message` does not contain a request, or contains one for
/// a name that `admits` rejects.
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
            "request for `{}` not admitted",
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

/// The hooks of a component's imported `wasi:http/handler`, which send a request to the
/// component that serves the name in the request's authority.
pub(crate) struct Router {
    pub(crate) inner: Weak<Inner>,
    /// The sending component.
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

/// The future of a request's I/O, which completes with the connection's error, if any.
pub type Io = BoxFuture<'static, Result<(), Error>>;

/// The kernel's access to the internet: resolving a name to addresses, and sending a request over
/// a connection to an address. Between these two steps the kernel decides which addresses a
/// request's host may reach ([`reaches`]), so a request is sent only to an address the kernel
/// checked.
pub trait Internet: Send + Sync + 'static {
    /// Returns the addresses the DNS name `name` resolves to.
    ///
    /// # Errors
    ///
    /// Returns the resolver's error if the name does not resolve.
    fn resolve(&self, name: &str) -> BoxFuture<'static, io::Result<Vec<IpAddr>>>;

    /// Sends `request` with `options` over a connection to `address`, verifying TLS against the
    /// request's host. Returns the response and its I/O.
    ///
    /// # Errors
    ///
    /// Returns the [`Error`] of the step that failed: the connection, TLS, HTTP or a timeout.
    fn send(
        &self,
        address: SocketAddr,
        request: HttpRequest,
        options: Option<RequestOptions>,
    ) -> BoxFuture<'static, Result<(HttpResponse, Io), Error>>;
}

/// Returns whether a connection to `host`, an address or a DNS name listed in a grant, may be
/// made to `address`, an address `host` resolved to. Returns true if `address` is not [`local`],
/// or if `host` is `address` itself.
pub(crate) fn reaches(host: &str, address: IpAddr) -> bool {
    let named = host.trim_start_matches('[').trim_end_matches(']');
    let named = named.parse::<IpAddr>().map(|named| named.to_canonical());
    !local(address) || named == Ok(address.to_canonical())
}

/// Returns whether `address` is local: an address of the host itself, of the networks it is on,
/// or of no single host.
///
/// An IPv4 address is local if it is loopback (`127.0.0.0/8`), private (RFC 1918), link-local
/// (`169.254.0.0/16`), shared (`100.64.0.0/10`, RFC 6598), in "this network" (`0.0.0.0/8`,
/// which includes the unspecified address), multicast, or the broadcast address. An IPv6 address
/// is local if it is loopback, unspecified, unique local (`fc00::/7`), link-local, multicast, or
/// in NAT64's local-use prefix (`64:ff9b:1::/48`, RFC 8215). An IPv6 address that embeds an IPv4
/// address, as IPv4-mapped (`::ffff:0:0/96`), IPv4-compatible (`::/96`) or in NAT64's well-known
/// prefix (`64:ff9b::/96`, RFC 6052), is local if the embedded address is.
pub(crate) fn local(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => local_v4(address),
        IpAddr::V6(address) => match embedded(address) {
            Some(embedded) => local_v4(embedded),
            None => {
                let [first, second, third, ..] = address.segments();
                address.is_unique_local()
                    || address.is_unicast_link_local()
                    || address.is_multicast()
                    || (first, second, third) == (0x64, 0xff9b, 1)
            }
        },
    }
}

/// Returns whether the IPv4 address `address` is [`local`].
fn local_v4(address: Ipv4Addr) -> bool {
    let [first, second, ..] = address.octets();
    address.is_loopback()
        || address.is_private()
        || address.is_link_local()
        || (first == 100 && (second & 0xc0) == 64)
        || first == 0
        || address.is_multicast()
        || address.is_broadcast()
}

/// Returns the IPv4 address embedded in `address`, if `address` is IPv4-mapped, IPv4-compatible
/// (including the loopback and unspecified addresses) or in NAT64's well-known prefix.
fn embedded(address: Ipv6Addr) -> Option<Ipv4Addr> {
    const NAT64: [u16; 6] = [0x64, 0xff9b, 0, 0, 0, 0];
    let segments = address.segments();
    if segments[..6] == NAT64 {
        let [.., a, b, c, d] = address.octets();
        return Some(Ipv4Addr::new(a, b, c, d));
    }
    address.to_ipv4()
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

/// Sends `request` with `options` through `internet`. Resolves the host once if it is a name,
/// and connects to the first address the host [`reaches`], at the request's port or the default
/// port of its scheme. Returns the response and its I/O.
///
/// # Errors
///
/// Returns [`Error::HttpRequestUriInvalid`] if the request has no host, [`Error::DnsError`] if
/// the host does not resolve, [`Error::DestinationIpProhibited`] if the host reaches none of the
/// addresses it resolves to, and the internet's error otherwise.
pub(crate) async fn send(
    internet: Arc<dyn Internet>,
    request: HttpRequest,
    options: Option<RequestOptions>,
) -> Result<(HttpResponse, Io), Error> {
    let uri = request.uri();
    let host = uri.host().ok_or(Error::HttpRequestUriInvalid)?.to_owned();
    let tls = uri.scheme() == Some(&Scheme::HTTPS);
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let resolved = match bare.parse::<IpAddr>() {
        Ok(address) => vec![address],
        Err(_) => internet
            .resolve(&host)
            .await
            .map_err(|error| Error::DnsError {
                rcode: Some(error.to_string()),
                info_code: None,
            })?,
    };
    let address = resolved
        .into_iter()
        .find(|address| reaches(&host, *address))
        .ok_or(Error::DestinationIpProhibited)?;
    internet
        .send(SocketAddr::new(address, port), request, options)
        .await
}

/// Sends `request` through `internet` ([`send`]) and returns the response. The request's I/O is
/// driven by a separate task until it ends.
///
/// # Errors
///
/// Returns [`send`]'s error if no response is received.
pub(crate) async fn fetch(
    internet: Arc<dyn Internet>,
    request: HttpRequest,
) -> Result<HttpResponse, Error> {
    let (response, io) = send(internet, request, None).await?;
    tokio::spawn(async move {
        if let Err(error) = io.await {
            tracing::debug!("request I/O failed: {error}");
        }
    });
    Ok(response)
}

/// The hooks of a component's `wasi:http/client`. A request is sent through the kernel's
/// [`Internet`] ([`send`]) if the component's grant allows it ([`grants`]), and denied otherwise.
pub(crate) struct Client {
    /// The authorities listed in the component's `http` grant.
    pub(crate) granted: Vec<Authority>,
    /// The internet that requests are sent through.
    pub(crate) internet: Arc<dyn Internet>,
}

impl WasiHttpHooks for Client {
    fn send_request(
        &mut self,
        request: HttpRequest,
        options: Option<RequestOptions>,
        _: Box<dyn Future<Output = Result<(), Error>> + Send>,
    ) -> Sent {
        if !grants(&self.granted, request.uri()) {
            return Box::new(async { Err(Error::HttpRequestDenied) });
        }
        let internet = Arc::clone(&self.internet);
        Box::new(async move {
            let (response, io) = send(internet, request, options).await?;
            let io: Box<dyn Future<Output = Result<(), Error>> + Send> = Box::new(io);
            Ok((response, io))
        })
    }
}

/// Defines `handle` of the import `import`, a version of `wasi:http/handler`, in `linker`. It
/// calls `wasmtime-wasi-http`'s client `send` through [`State::routed`], whose hooks are the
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

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use http::Uri;
    use http::uri::Authority;

    use super::{grants, local, reaches};

    /// Returns `text` as an address.
    fn address(text: &str) -> IpAddr {
        text.parse().expect("an address")
    }

    #[test]
    fn an_address_is_local_where_it_is_of_the_host_its_networks_or_no_one_host() {
        let table = [
            ("127.0.0.1", true),
            ("127.255.0.1", true),
            ("10.0.0.1", true),
            ("172.16.0.1", true),
            ("172.31.255.255", true),
            ("192.168.1.1", true),
            ("169.254.169.254", true),
            ("100.64.0.1", true),
            ("100.127.255.255", true),
            ("0.0.0.0", true),
            ("0.1.2.3", true),
            ("224.0.0.1", true),
            ("239.255.255.250", true),
            ("255.255.255.255", true),
            ("::1", true),
            ("::", true),
            ("fc00::1", true),
            ("fd00::1", true),
            ("fe80::1", true),
            ("ff02::1", true),
            ("::ffff:127.0.0.1", true),
            ("::ffff:10.0.0.1", true),
            ("::ffff:100.64.0.1", true),
            ("::ffff:255.255.255.255", true),
            ("::127.0.0.1", true),
            ("64:ff9b::7f00:1", true),
            ("64:ff9b::a9fe:a9fe", true),
            ("64:ff9b::6440:1", true),
            ("64:ff9b:1::8c52:7006", true),
            ("140.82.112.6", false),
            ("100.63.255.255", false),
            ("100.128.0.1", false),
            ("172.32.0.1", false),
            ("1.1.1.1", false),
            ("2606:50c0:8000::154", false),
            ("::ffff:140.82.112.6", false),
            ("64:ff9b::8c52:7006", false),
        ];
        for (text, expected) in table {
            assert_eq!(local(address(text)), expected, "{text}");
        }
    }

    #[test]
    fn a_name_reaches_a_public_address() {
        assert!(reaches("api.github.com", address("140.82.112.6")));
        assert!(reaches("api.github.com", address("2606:50c0:8000::154")));
    }

    #[test]
    fn a_name_reaches_no_local_address() {
        for local in [
            "127.0.0.1",
            "::1",
            "100.64.0.1",
            "::ffff:10.0.0.1",
            "64:ff9b::7f00:1",
        ] {
            assert!(!reaches("api.github.com", address(local)), "{local}");
        }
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

    #[test]
    fn a_grant_of_a_local_address_reaches_that_address_alone() {
        assert!(reaches("10.0.0.5", address("10.0.0.5")));
        assert!(reaches("[::1]", address("::1")));
        assert!(reaches("127.0.0.1", address("::ffff:127.0.0.1")));
        assert!(!reaches("10.0.0.5", address("10.0.0.6")));
    }
}
