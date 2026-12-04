//! app-template: `src/index.html`, answered at `/`.
//!
//! | Request | Answer |
//! |---|---|
//! | `GET /`, `HEAD /` | `200`, the page as `text/html; charset=utf-8` |
//! | Another method at `/` | `405`, with `Allow: GET, HEAD` |
//! | Any other path | `404` |
//!
//! [`answer`] is a plain function, which `cargo test` tests on this machine's own target; the
//! export moves values between it and the host.

use http::header::{ALLOW, CONTENT_TYPE};
use http::{Method, Response, StatusCode};
use wasip3::http::types::{ErrorCode, Request};
use wasip3::http_compat::{http_from_wasi_request, http_into_wasi_response};

/// The bindings of `wit/world.wit`.
mod bindings {
    wit_bindgen::generate!({ path: "wit", world: "app", generate_all });
}

wasip3::http::service::export!(App);

/// The page.
const PAGE: &str = include_str!("index.html");

struct App;

impl wasip3::exports::http::handler::Guest for App {
    async fn handle(request: Request) -> Result<wasip3::http::types::Response, ErrorCode> {
        let request = http_from_wasi_request(request)?;
        // The imports of `wit/world.wit`, each imported once called:
        // let views = bindings::wasi::keyvalue::store::open("").and_then(|b| b.get("views"));
        // let photos = bindings::wasi::blobstore::blobstore::get_container("photos");
        // let greeting = bindings::wasi::config::store::get("greeting");
        http_into_wasi_response(answer(request.method(), request.uri().path()))
    }
}

/// Returns the answer to `method` at `path`: the page at `/`, read by `GET` or `HEAD`.
fn answer(method: &Method, path: &str) -> Response<String> {
    let response = Response::builder();
    let response = match (method, path) {
        (&Method::GET | &Method::HEAD, "/") => response
            .header(CONTENT_TYPE, "text/html; charset=utf-8")
            .body(PAGE.to_owned()),
        (_, "/") => response
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header(ALLOW, "GET, HEAD")
            .body(String::new()),
        _ => response.status(StatusCode::NOT_FOUND).body(String::new()),
    };
    response.expect("a response of constant parts")
}

#[cfg(test)]
mod tests {
    use super::*;

    // The page is answered at `/` alone, as HTML, to `GET` and `HEAD`.
    #[test]
    fn answers_the_page_at_the_root_alone() {
        let page = answer(&Method::GET, "/");
        assert_eq!(page.status(), StatusCode::OK);
        assert_eq!(page.headers()[CONTENT_TYPE], "text/html; charset=utf-8");
        assert_eq!(page.body(), PAGE);
        assert_eq!(answer(&Method::HEAD, "/").status(), StatusCode::OK);
        let post = answer(&Method::POST, "/");
        assert_eq!(post.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(post.headers()[ALLOW], "GET, HEAD");
        for path in ["/index.html", "/missing", "//"] {
            assert_eq!(answer(&Method::GET, path).status(), StatusCode::NOT_FOUND);
        }
    }
}
