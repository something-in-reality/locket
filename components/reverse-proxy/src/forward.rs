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

#[cfg(test)]
mod tests {
    use super::*;

    fn request(uri: &str, headers: &[(&str, &str)]) -> Request<()> {
        let mut builder = Request::builder().uri(uri);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(()).expect("a request")
    }

    #[test]
    fn a_request_keeps_its_credentials_and_goes_to_the_https_url_of_its_name() {
        let headers = [
            ("host", "App.example.org"),
            ("authorization", "Bearer mine"),
            ("cookie", "theme=dark"),
        ];
        let request = forwarded(request("/a?b", &headers)).expect("an authority");
        assert_eq!(request.uri(), "https://app.example.org/a?b");
        assert_eq!(request.headers()[header::AUTHORIZATION], "Bearer mine");
        assert_eq!(request.headers()[header::COOKIE], "theme=dark");
        assert!(!request.headers().contains_key(header::HOST));
    }

    #[test]
    fn the_headers_of_the_client_s_connection_are_not_forwarded() {
        let headers = [
            ("host", "app.example.org"),
            ("connection", "keep-alive, x-hop"),
            ("x-hop", "1"),
            ("keep-alive", "timeout=5"),
            ("x-end", "1"),
        ];
        let request = forwarded(request("/", &headers)).expect("forwarded");
        let names: Vec<_> = request.headers().keys().map(HeaderName::as_str).collect();
        assert_eq!(names, ["x-end"]);
    }

    #[test]
    fn a_request_without_an_authority_is_not_forwarded() {
        assert!(forwarded(request("/", &[])).is_none());
    }

    #[test]
    fn port_80_redirects_to_the_https_url_at_the_name_without_its_port() {
        let request = request("/a?b", &[("host", "app.example.org:80")]);
        assert_eq!(
            secure(&request).expect("a URL"),
            "https://app.example.org/a?b"
        );
    }
}
