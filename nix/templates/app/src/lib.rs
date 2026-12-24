//! `app`: answers each request for its hostnames with its greeting, the setting `greeting`.

use wasip3::http::types::{ErrorCode, Request, Response};
use wasip3::http_compat::{http_from_wasi_request, http_into_wasi_response};

wasip3::http::service::export!(App);

/// The component: it exports `wasi:http/handler`.
struct App;

impl wasip3::exports::http::handler::Guest for App {
    async fn handle(request: Request) -> Result<Response, ErrorCode> {
        let request = http_from_wasi_request(request)?;
        let greeting = std::env::var("greeting")
            .map_err(|error| ErrorCode::InternalError(Some(format!("`greeting`: {error}"))))?;
        let answer = format!("{greeting} from {}\n", request.uri().path());
        http_into_wasi_response(http::Response::new(answer))
    }
}
