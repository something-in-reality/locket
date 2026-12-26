//! Publishes the comments on the pages of a website, and lists them.
//!
//! ```text
//! $ curl https://example.org/hello --json '{ "author": "Alice", "text": "Welcome!" }'
//! $ curl https://example.org/hello
//! Alice: Welcome!
//! ```

wit_bindgen::generate!({ additional_derives: [serde::Deserialize] });

use example::comments::comment;
use http::{Method, Response, StatusCode};
use http_body_util::BodyExt;
use wasip3::{
    exports::http::handler::Guest,
    http::types::{self, ErrorCode},
    http_compat::{Request, http_from_wasi_request, http_into_wasi_response},
};

struct Comments;

wasip3::http::service::export!(Comments);

impl Guest for Comments {
    async fn handle(request: types::Request) -> Result<types::Response, ErrorCode> {
        http_into_wasi_response(respond(http_from_wasi_request(request)?).await?)
    }
}

async fn respond(request: Request) -> Result<Response<String>, ErrorCode> {
    let page = request.uri().path().trim_matches('/').to_owned();
    let comments = comment::list(page.clone()).await;
    let (status, body) = match *request.method() {
        Method::GET => {
            let lines = comments.iter().map(|(_, it)| format!("{}: {}\n", it.author, it.text));
            (StatusCode::OK, lines.collect())
        }
        Method::POST => match serde_json::from_slice(&request.collect().await?.to_bytes()) {
            Ok(comment) => {
                comment::publish(&format!("{page}/{:06}", comments.len()), Some(&comment));
                (StatusCode::CREATED, String::new())
            }
            Err(error) => (StatusCode::BAD_REQUEST, error.to_string()),
        },
        _ => (StatusCode::METHOD_NOT_ALLOWED, String::new()),
    };
    let mut response = Response::new(body);
    *response.status_mut() = status;
    Ok(response)
}
