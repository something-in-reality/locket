//! A component that reads a file, so it imports `wasi:filesystem`, outside an app's world.

use wasip3::http::types::{ErrorCode, Request, Response};
use wasip3::http_compat::http_into_wasi_response;

struct App;

wasip3::http::service::export!(App);

impl wasip3::exports::http::handler::Guest for App {
    async fn handle(_request: Request) -> Result<Response, ErrorCode> {
        let hosts = std::fs::read_to_string("/etc/hosts").unwrap_or_default();
        http_into_wasi_response(http::Response::new(hosts))
    }
}
