//! The HTTP that the proxy serves itself: the requests of an app's hostname, which it sends to the app, and
//! port 80, which redirects to HTTPS.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode, Uri, header};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt as _, Empty};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use locket::schema::Hostname;
use locket::schema::proxy::{HTTPS, Port, Table};
use tokio::io::{AsyncRead, AsyncWrite};
use wasip3::http::types::ErrorCode;
use wasip3::http_compat::{http_from_wasi_response, http_into_wasi_request};

use crate::bindings::wasi::http::handler;
use crate::io::Idle;
use crate::state;

pub(crate) type Body = UnsyncBoxBody<Bytes, Box<dyn std::error::Error + Send + Sync>>;

/// The longest that a connection sends and receives nothing.
const IDLE: Duration = Duration::from_secs(60);

/// The fields that concern one connection alone (RFC 9110 §7.6.1), which `wasi:http` refuses to carry,
/// beside those that `Connection` names.
const HOP_BY_HOP: [&str; 9] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "transfer-encoding",
    "upgrade",
    "http2-settings",
];

/// Removes from `headers` each field that concerns one connection alone.
pub(crate) fn hop_by_hop(headers: &mut HeaderMap) {
    let named: Vec<String> = (headers.get_all(header::CONNECTION).iter())
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|name| name.trim().to_ascii_lowercase())
        .collect();
    for name in named.iter().map(String::as_str).chain(HOP_BY_HOP) {
        headers.remove(name);
    }
}

/// Serves the HTTP/1.1 requests of `io`, a connection from `client` to `name` with its TLS ended, by
/// sending each to the app that has it.
pub(crate) async fn serve<T>(io: T, name: Hostname, client: SocketAddr) -> Result<(), hyper::Error>
where
    T: AsyncRead + AsyncWrite + Unpin + 'static,
{
    let service = service_fn(move |request| {
        let name = name.clone();
        async move { Ok::<_, Infallible>(forward(request, &name, client).await) }
    });
    http1::Builder::new()
        .serve_connection(TokioIo::new(Idle::new(io, IDLE)), service)
        .await
}

/// Sends `request` to the app `name` and returns its response: `421` where the `Host` is not `name`, and `502` where
/// the app gives none.
async fn forward(
    request: Request<Incoming>,
    name: &Hostname,
    client: SocketAddr,
) -> Response<Body> {
    if request.method() == Method::CONNECT {
        return status(StatusCode::METHOD_NOT_ALLOWED);
    }
    if !addressed(request.headers(), name) {
        return status(StatusCode::MISDIRECTED_REQUEST);
    }
    match send(request, name, client).await {
        Ok(response) => response,
        Err(code) => {
            eprintln!("a request to `{name}` failed: {code:?}");
            status(StatusCode::BAD_GATEWAY)
        }
    }
}

/// Returns whether a request with `headers` is for `name`: it names no other host.
pub(crate) fn addressed(headers: &HeaderMap, name: &Hostname) -> bool {
    !headers.contains_key(header::HOST) || host(headers).as_ref() == Some(name)
}

/// Returns the hostname in the `Host` field of `headers`, without its port.
fn host(headers: &HeaderMap) -> Option<Hostname> {
    let host = headers.get(header::HOST)?.to_str().ok()?;
    let host = host.rsplit_once(':').map_or(host, |(host, _)| host);
    host.to_ascii_lowercase().parse().ok()
}

/// Sends `request` to the app that has the hostname `name`, with an absolute URI and the `Forwarded` field
/// (RFC 7239) of `client` in place of any that the client sent.
async fn send(
    request: Request<Incoming>,
    name: &Hostname,
    client: SocketAddr,
) -> Result<Response<Body>, ErrorCode> {
    let (mut parts, body) = request.into_parts();
    let path = parts.uri.path_and_query().map_or("/", |path| path.as_str());
    parts.uri = Uri::builder()
        .scheme("https")
        .authority(name.as_str())
        .path_and_query(path)
        .build()
        .map_err(|_| ErrorCode::HttpRequestUriInvalid)?;
    parts.headers.remove(header::HOST);
    hop_by_hop(&mut parts.headers);
    parts
        .headers
        .insert(header::FORWARDED, forwarded(client.ip()));
    let request = http_into_wasi_request(Request::from_parts(parts, body))?;
    let response = http_from_wasi_response(handler::handle(request).await?)?;
    Ok(response.map(|body| {
        body.map_err(|code| format!("{code:?}").into())
            .boxed_unsync()
    }))
}

pub(crate) fn forwarded(client: IpAddr) -> HeaderValue {
    let node = match client.to_canonical() {
        IpAddr::V4(address) => address.to_string(),
        IpAddr::V6(address) => format!("\"[{address}]\""),
    };
    HeaderValue::from_str(&format!("for={node};proto=https"))
        .expect("an address and a scheme are a field's value")
}

pub(crate) async fn redirect<T>(io: T) -> Result<(), hyper::Error>
where
    T: AsyncRead + AsyncWrite + Unpin + 'static,
{
    let service = service_fn(|request: Request<Incoming>| async move {
        let served = state::served();
        let names = served
            .as_ref()
            .map(|served| https(&served.table))
            .unwrap_or_default();
        let path = request.uri().path_and_query();
        let path = path.map_or("/", |path| path.as_str());
        let response = match location(host(request.headers()), path, &names) {
            Some(location) => {
                let mut response = status(StatusCode::PERMANENT_REDIRECT);
                response.headers_mut().insert(header::LOCATION, location);
                response
            }
            None => status(StatusCode::NOT_FOUND),
        };
        Ok::<_, Infallible>(response)
    });
    http1::Builder::new()
        .serve_connection(TokioIo::new(Idle::new(io, IDLE)), service)
        .await
}

/// Returns the hostnames that `table` serves on port 443, which port 80 redirects.
fn https(table: &Table) -> BTreeSet<&Hostname> {
    match table.ports.get(&HTTPS) {
        Some(Port::Named(names)) => names.keys().collect(),
        Some(Port::Raw(name, _)) => BTreeSet::from([name]),
        None => BTreeSet::new(),
    }
}

/// Returns where a request on port 80 for `path` of `host` is redirected, if `names` has the host.
pub(crate) fn location(
    host: Option<Hostname>,
    path: &str,
    names: &BTreeSet<&Hostname>,
) -> Option<HeaderValue> {
    let host = host.filter(|host| names.contains(host))?;
    HeaderValue::from_str(&format!("https://{host}{path}")).ok()
}

pub(crate) fn status(status: StatusCode) -> Response<Body> {
    let body = Empty::new().map_err(|never| match never {}).boxed_unsync();
    let mut response = Response::new(body);
    *response.status_mut() = status;
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asking(host: &'static str) -> HeaderMap {
        HeaderMap::from_iter([(header::HOST, HeaderValue::from_static(host))])
    }

    #[test]
    fn port_80_redirects_a_served_name_to_https_alone() {
        let site = Hostname::from_static("example.org");
        let location = |headers| location(host(&headers), "/a?b=c", &BTreeSet::from([&site]));
        let expected = HeaderValue::from_static("https://example.org/a?b=c");
        assert_eq!(location(asking("Example.org:80")), Some(expected));
        assert_eq!(location(asking("other.example.org")), None);
        assert_eq!(location(HeaderMap::new()), None);
    }

    #[test]
    fn a_request_is_for_the_name_of_its_connection_unless_its_host_names_another() {
        let name = Hostname::from_static("example.org");
        assert!(addressed(&asking("Example.org:443"), &name));
        assert!(addressed(&HeaderMap::new(), &name));
        assert!(!addressed(&asking("other.example.org"), &name));
    }

    #[test]
    fn the_fields_of_one_connection_are_not_carried() {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("connection", "keep-alive, X-Trace"),
            ("x-trace", "1"),
            ("transfer-encoding", "chunked"),
            ("accept", "*/*"),
        ] {
            headers.insert(name, HeaderValue::from_static(value));
        }
        hop_by_hop(&mut headers);
        let left: Vec<&str> = headers.keys().map(|name| name.as_str()).collect();
        assert_eq!(left, ["accept"]);
    }

    #[test]
    fn a_request_is_forwarded_for_its_client_over_https() {
        let of = |client: &str| forwarded(client.parse().expect("an address"));
        assert_eq!(of("::ffff:203.0.113.7"), "for=203.0.113.7;proto=https");
        assert_eq!(of("2001:db8::7"), "for=\"[2001:db8::7]\";proto=https");
    }
}
