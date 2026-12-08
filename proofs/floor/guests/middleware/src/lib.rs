//! A `wasi:http/middleware`: each request gains the header `x-middleware` and is forwarded through
//! the imported `wasi:http/handler`, its body streamed through. It also states a `locket-caller`
//! of its own, which the kernel replaces.

use http::HeaderValue;
use http_body_util::BodyExt as _;
use wasip3::http::types::{self, ErrorCode};
use wasip3::http_compat::{http_from_wasi_request, http_into_wasi_request};

mod bindings {
    wit_bindgen::generate!({
        path: "wit",
        world: "floor:middleware/guest",
        with: {
            "wasi:http/types@0.3.2": wasip3::http::types,
            "wasi:clocks/types@0.3.2": wasip3::clocks::types,
            "wasi:http/handler@0.3.2": generate,
        },
    });
}

wasip3::http::service::export!(Middleware);

struct Middleware;

impl wasip3::exports::http::handler::Guest for Middleware {
    async fn handle(request: types::Request) -> Result<types::Response, ErrorCode> {
        let mut request = http_from_wasi_request(request)?;
        let headers = request.headers_mut();
        headers.insert("x-middleware", HeaderValue::from_static("1"));
        headers.insert("locket-caller", HeaderValue::from_static("forged-by-middleware"));
        // A body of another type than the one received is written into a new request.
        let request = http_into_wasi_request(request.map(|body| body.boxed_unsync()))?;
        bindings::wasi::http::handler::handle(request).await
    }
}
