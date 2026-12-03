//! app-template: a page, built into the component, answered at `/`.

use http::header::{ALLOW, CONTENT_TYPE};
use http::{Method, Response, StatusCode};
use wasip3::http::types::{ErrorCode, Request};
use wasip3::http_compat::{http_from_wasi_request, http_into_wasi_response};

wasip3::http::service::export!(Site);

/// The page.
const PAGE: &str = include_str!("index.html");

struct Site;

impl wasip3::exports::http::handler::Guest for Site {
    async fn handle(request: Request) -> Result<wasip3::http::types::Response, ErrorCode> {
        let request = http_from_wasi_request(request)?;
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
