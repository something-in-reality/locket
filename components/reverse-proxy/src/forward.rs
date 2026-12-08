//! What `reverse-proxy` does to a request on its way to the handler of its name, and to the
//! response on its way back. The request keeps its authority and its credentials as they came,
//! and the token of a browser's session cookie is also its bearer token (`locket::SESSION`), which
//! the kernel verifies; a `401` to a browser becomes a redirect to the first name of the
//! component that issues tokens.

use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::uri::{Authority, PathAndQuery, Scheme};
use http::{Request, StatusCode, Uri};
use locket::declaration::Declaration;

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

/// Returns the name a person signs in at: the first name of the component `declaration` states
/// issues tokens, in lowercase, where it has one.
pub(crate) fn sign_in(declaration: &Declaration) -> Option<String> {
    let issuer = declaration.issuer.as_ref()?;
    let component = declaration.components.get(&issuer.component)?;
    component
        .names
        .first()
        .map(|name| name.to_ascii_lowercase())
}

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
/// and path, without a `Host` header or the headers of the client's connection, and with the
/// token of its session cookie as `authorization: Bearer` where it has no `authorization` of its
/// own.
///
/// Returns `None` where the request names no authority.
pub(crate) fn forwarded<B>(mut request: Request<B>) -> Option<Request<B>> {
    let authority = authority(&request)?;
    *request.uri_mut() = https(authority, request.uri().path_and_query());
    let headers = request.headers_mut();
    strip(headers);
    headers.remove(header::HOST);
    let bearer = session(headers)
        .filter(|_| !headers.contains_key(header::AUTHORIZATION))
        .map(|token| {
            HeaderValue::try_from(format!("Bearer {token}"))
                .expect("a cookie's visible ASCII makes a header value")
        });
    if let Some(bearer) = bearer {
        headers.insert(header::AUTHORIZATION, bearer);
    }
    Some(request)
}

/// Returns the URL to redirect a request on port 80 to: its `https` URL, at its name without the
/// port.
pub(crate) fn secure<B>(request: &Request<B>) -> Option<Uri> {
    let authority = authority(request)?;
    let host = authority.host().parse().ok()?;
    Some(https(host, request.uri().path_and_query()))
}

/// Returns whether a request of `headers` accepts HTML, as a browser's navigation does.
pub(crate) fn page(headers: &HeaderMap) -> bool {
    let accepts = headers.get_all(header::ACCEPT).iter();
    accepts
        .filter_map(|value| value.to_str().ok())
        .any(|accept| accept.contains("text/html"))
}

/// Returns where to redirect a request to `url` answered with `status` instead: the page of
/// `sign_in` with `url` as its parameter `to`, where the status is `401`, the request is for a
/// [`page`], and `url` is not at `sign_in` itself.
pub(crate) fn redirect(
    status: StatusCode,
    page: bool,
    url: &Uri,
    sign_in: Option<&str>,
) -> Option<HeaderValue> {
    let sign_in = sign_in?;
    if status != StatusCode::UNAUTHORIZED || !page || url.host() == Some(sign_in) {
        return None;
    }
    let location =
        url::Url::parse_with_params(&format!("https://{sign_in}/"), [("to", url.to_string())]);
    HeaderValue::try_from(location.ok()?.as_str()).ok()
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

/// Returns the value of the cookie [`locket::SESSION`] among `headers`' cookies (RFC 6265 §5.4).
fn session(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == locket::SESSION)
        .map(|(_, value)| value.trim_matches('"'))
        .filter(|value| !value.is_empty())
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
    fn the_session_cookie_is_kept_and_its_token_is_the_bearer_token() {
        let cookie = format!("theme=dark; {}=v4.public.abc; other=1", locket::SESSION);
        let request = request("/a?b", &[("host", "App.example.org"), ("cookie", &cookie)]);
        let request = forwarded(request).expect("an authority");
        assert_eq!(request.uri(), "https://app.example.org/a?b");
        assert_eq!(
            request.headers()[header::AUTHORIZATION],
            "Bearer v4.public.abc"
        );
        assert_eq!(request.headers()[header::COOKIE], cookie.as_str());
        assert!(!request.headers().contains_key(header::HOST));
    }

    #[test]
    fn an_authorization_of_the_request_s_own_is_kept() {
        let cookie = format!("{}=v4.public.abc", locket::SESSION);
        let headers = [
            ("authorization", "Bearer mine"),
            ("cookie", cookie.as_str()),
        ];
        let request = forwarded(request("https://app.example.org/", &headers)).expect("forwarded");
        assert_eq!(request.headers()[header::AUTHORIZATION], "Bearer mine");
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

    #[test]
    fn a_401_to_a_browser_redirects_to_sign_in_with_the_page_it_came_from() {
        let url: Uri = "https://app.example.org/a?b=c&d".parse().expect("a URL");
        let sign_in = Some("auth.example.org");
        let location = redirect(StatusCode::UNAUTHORIZED, true, &url, sign_in).expect("a redirect");
        let expected = "https://auth.example.org/?to=https%3A%2F%2Fapp.example.org%2Fa%3Fb%3Dc%26d";
        assert_eq!(location, expected);
        assert_eq!(redirect(StatusCode::FORBIDDEN, true, &url, sign_in), None);
        assert_eq!(redirect(StatusCode::UNAUTHORIZED, true, &url, None), None);
        assert_eq!(
            redirect(StatusCode::UNAUTHORIZED, false, &url, sign_in),
            None
        );
        let own: Uri = "https://auth.example.org/".parse().expect("a URL");
        assert_eq!(
            redirect(StatusCode::UNAUTHORIZED, true, &own, sign_in),
            None
        );
    }

    #[test]
    fn a_page_is_a_request_that_accepts_html() {
        let mut headers = HeaderMap::new();
        assert!(!page(&headers));
        headers.insert(header::ACCEPT, HeaderValue::from_static("application/json"));
        assert!(!page(&headers));
        headers.append(
            header::ACCEPT,
            HeaderValue::from_static("text/html,*/*;q=0.8"),
        );
        assert!(page(&headers));
    }
}
