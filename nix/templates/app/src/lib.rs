//! `app`: answers each request for its hostnames with its greeting, the setting `greeting`.

use bindings::exports::wasi::http::handler::Guest;
use bytes::Bytes;
use http_body_util::Full;
use wasip3::http::types::{ErrorCode, Request, Response};
use wasip3::http_compat::{http_from_wasi_request, http_into_wasi_response};

/// The component: it exports `wasi:http/handler`.
struct App;

impl Guest for App {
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

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`App`].
mod bindings {
    use super::App;

    wit_bindgen::generate!({
        path: ".",
        world: "app:app/app",
        with: {
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
        },
    });

    export!(App with_types_in self);
}
