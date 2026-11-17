//! A component over `belmont:log`: `/read/<topic>` answers the topic's records, one
//! `<offset> <author> <payload>` line each; `/append/<topic>` appends the request's path to the
//! topic and answers the offset, or 403 and the refusal; `/time` answers the system clock.

use std::fmt::Write as _;

use http::StatusCode;
use wasip3::http::types::{ErrorCode, Request, Response};
use wasip3::http_compat::{http_from_wasi_request, http_into_wasi_response};

wit_bindgen::generate!({
    path: "../../../crates/apps/wit",
    world: "belmont:app/imports",
    generate_all,
});

use belmont::log::log;

struct App;

wasip3::http::service::export!(App);

impl wasip3::exports::http::handler::Guest for App {
    async fn handle(request: Request) -> Result<Response, ErrorCode> {
        let request = http_from_wasi_request(request)?;
        let path = request.uri().path();
        let (status, body) = if let Some(topic) = path.strip_prefix("/read/") {
            let mut body = String::new();
            for record in log::read(topic, 0).collect().await {
                let payload = String::from_utf8_lossy(&record.payload);
                _ = writeln!(body, "{} {} {payload}", record.offset, record.author);
            }
            (StatusCode::OK, body)
        } else if let Some(topic) = path.strip_prefix("/append/") {
            match log::append(topic.to_owned(), path.as_bytes().to_vec()).await {
                Ok(offset) => (StatusCode::OK, format!("{offset}\n")),
                Err(reason) => (StatusCode::FORBIDDEN, format!("{reason}\n")),
            }
        } else if path == "/time" {
            (
                StatusCode::OK,
                format!("{:?}\n", std::time::SystemTime::now()),
            )
        } else {
            (StatusCode::NOT_FOUND, format!("no route {path}\n"))
        };
        let mut response = http::Response::new(body);
        *response.status_mut() = status;
        http_into_wasi_response(response)
    }
}
