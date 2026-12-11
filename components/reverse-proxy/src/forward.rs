//! What `reverse-proxy` does to a request on its way to the handler of its name. The request
//! keeps its authority and its credentials as they came.

use http::header::{self, HeaderMap, HeaderName};
use http::uri::{Authority, PathAndQuery, Scheme};
use http::{Request, Uri};

/// The headers of one connection, which a forwarded request does not carry (RFC 9110 §7.6.1).
static HOP_BY_HOP: [HeaderName; 7] = [
    header::CONNECTION,
    HeaderName::from_static("keep-alive"),
    HeaderName::from_static("proxy-connection"),
    header::TRANSFER_ENCODING,
    header::UPGRADE,
    header::TE,
    HeaderName::from_static("http2-settings"),
];

/// Returns the authority `request` is for, in lowercase: its URI's, as HTTP/2's `:authority`
/// gives it, or else its `Host` header's.
fn authority<B>(request: &Request<B>) -> Option<Authority> {
    let authority = match request.uri().authority() {
        Some(authority) => authority.as_str(),
        None => request.headers().get(header::HOST)?.to_str().ok()?,
    };
    authority.to_ascii_lowercase().parse().ok()
}

/// Returns `request` as the handler of its name takes it: to the `https` URL of its authority
/// and path, without a `Host` header or the headers of the client's connection.
///
/// Returns `None` where the request names no authority.
pub(crate) fn forwarded<B>(mut request: Request<B>) -> Option<Request<B>> {
    let authority = authority(&request)?;
    *request.uri_mut() = https(authority, request.uri().path_and_query());
    let headers = request.headers_mut();
    strip(headers);
    headers.remove(header::HOST);
    Some(request)
}

/// Returns the URL to redirect a request on port 80 to: its `https` URL, at its name without the
/// port.
pub(crate) fn secure<B>(request: &Request<B>) -> Option<Uri> {
    let authority = authority(request)?;
    let host = authority.host().parse().ok()?;
    Some(https(host, request.uri().path_and_query()))
}

/// Returns the `https` URL of `authority` and `path`.
fn https(authority: Authority, path: Option<&PathAndQuery>) -> Uri {
    let mut parts = http::uri::Parts::default();
    parts.scheme = Some(Scheme::HTTPS);
    parts.authority = Some(authority);
    parts.path_and_query = Some(
        path.cloned()
            .unwrap_or_else(|| PathAndQuery::from_static("/")),
    );
    Uri::from_parts(parts).expect("a scheme, an authority and a path make a URI")
}

/// Removes the headers of one connection from `headers`: those [`HOP_BY_HOP`] lists and those
/// its `Connection` header names.
fn strip(headers: &mut HeaderMap) {
    let named: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| HeaderName::try_from(name.trim()).ok())
        .collect();
    for name in HOP_BY_HOP.iter().chain(&named) {
        headers.remove(name);
    }
}
