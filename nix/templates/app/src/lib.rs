//! `app`: answers each request for its hostnames with its greeting, the setting `greeting`.

use bytes::Bytes;
use http_body_util::Full;
use wasip3::http::types::{ErrorCode, Request, Response};
use wasip3::http_compat::{http_from_wasi_request, http_into_wasi_response};

wasip3::http::service::export!(App);

/// The component: it exports `wasi:http/handler`.
struct App;

impl wasip3::exports::http::handler::Guest for App {
    async fn handle(request: Request) -> Result<Response, ErrorCode> {
        let request = http_from_wasi_request(request)?;
        let greeting: String = locket::setting("greeting")
            .map_err(|error| ErrorCode::InternalError(Some(error.to_string())))?;
        let body = answer(&greeting, request.uri().path());
        http_into_wasi_response(http::Response::new(Full::new(Bytes::from(body))))
    }
}

/// Returns the answer `greeting` gives a request for `path`.
fn answer(greeting: &str, path: &str) -> String {
    format!("{greeting} from {path}\n")
}
