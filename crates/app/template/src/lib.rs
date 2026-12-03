//! app-template: a page, built into the component, answered at `/`; and each record of its topic
//! `notes` handed on to its topic `shouted` with its text and each blob it names upper-cased.
//!
//! The logic is plain functions, which `cargo test` tests on this machine's own target; the
//! exports are shims that move values between them and the host.

use futures::join;
use http::header::{ALLOW, CONTENT_TYPE};
use http::{Method, Response, StatusCode};
use wasip3::http::types::{ErrorCode, Request};
use wasip3::http_compat::{http_from_wasi_request, http_into_wasi_response};

use topics::app_template::topics::shouted::{self, Shout};
use topics::exports::app_template::topics::notes::{self, Note};
use topics::locket::app::blobs;
use topics::locket::app::types::{Blob, Refusal};

wasip3::http::service::export!(Site);

/// The bindings of `wit/topics.wit`'s world.
mod topics {
    wit_bindgen::generate!({ path: "wit", world: "app-template:topics/app", generate_all });
}

topics::export!(Site with_types_in topics);

/// The page.
const PAGE: &str = include_str!("index.html");

/// The bytes a blob is copied in at a time.
const CHUNK: usize = 64 * 1024;

struct Site;

impl wasip3::exports::http::handler::Guest for Site {
    async fn handle(request: Request) -> Result<wasip3::http::types::Response, ErrorCode> {
        let request = http_from_wasi_request(request)?;
        http_into_wasi_response(answer(request.method(), request.uri().path()))
    }
}

impl notes::Guest for Site {
    async fn handle(key: Vec<u8>, value: Option<Note>, blobs: Vec<Blob>) -> Result<(), Refusal> {
        let mut copies = Vec::new();
        for blob in blobs {
            copies.push(copy(blob).await.map_err(Refusal::Retry)?);
        }
        let shout = value.map(|note| Shout {
            text: shouted(&note.text),
        });
        shouted::handle(key, shout, copies).await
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

/// Returns `text` shouted: its ASCII letters upper-cased.
fn shouted(text: &str) -> String {
    text.to_ascii_uppercase()
}

/// Upper-cases the ASCII letters of `chunk`, a piece of a blob.
fn shout(chunk: &mut [u8]) {
    chunk.make_ascii_uppercase();
}

/// Returns a copy of `blob` with its ASCII letters upper-cased, streamed a chunk at a time, or
/// why it cannot be read.
async fn copy(blob: Blob) -> Result<Blob, String> {
    let mut reader = blobs::read(blob)
        .await
        .map_err(|refused| format!("a blob is not read: {refused:?}"))?;
    let (mut writer, data) = topics::wit_stream::new();
    let pipe = async move {
        loop {
            let (_, mut chunk) = reader.read(Vec::with_capacity(CHUNK)).await;
            if chunk.is_empty() {
                break;
            }
            shout(&mut chunk);
            writer.write_all(chunk).await;
        }
    };
    let (copy, ()) = join!(blobs::add(data), pipe);
    Ok(copy)
}

#[cfg(test)]
mod tests {
    use super::*;

    // `/` is the page, read by `GET` or `HEAD`; another method is refused and another path is
    // not found.
    #[test]
    fn answers_the_page_at_its_root() {
        let page = answer(&Method::GET, "/");
        assert_eq!(page.status(), StatusCode::OK);
        assert!(page.body().contains("<h1>app-template</h1>"));
        let post = answer(&Method::POST, "/");
        assert_eq!(post.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(
            answer(&Method::GET, "/missing").status(),
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn shouts_letters_alone() {
        assert_eq!(shouted("a page, 2."), "A PAGE, 2.");
        let mut chunk = *b"a page, 2.";
        shout(&mut chunk);
        assert_eq!(&chunk, b"A PAGE, 2.");
    }
}
