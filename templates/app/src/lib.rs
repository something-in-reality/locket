//! app-template: a page, built into the component, answered at `/`; and each record it is
//! handed counted under its key, with an upper-cased copy of each blob the record names, on its
//! own topic `seen`.
//!
//! The logic is plain functions, which `cargo test` tests on this machine's own target; the
//! exports are shims that move bytes between them and the host.

use futures::join;
use http::header::{ALLOW, CONTENT_TYPE};
use http::{Method, Response, StatusCode};
use wasip3::http::types::{ErrorCode, Request};
use wasip3::http_compat::{http_from_wasi_request, http_into_wasi_response};

use records::locket::app::types::{Blob, Entry, Handed, Handled, Output};
use records::locket::app::{blobs, state};

wasip3::http::service::export!(Site);

/// The bindings of `wit/app.wit`.
mod records {
    wit_bindgen::generate!({ path: "wit", world: "locket:app/app" });
}

records::export!(Site with_types_in records);

/// The page.
const PAGE: &str = include_str!("index.html");

/// The topic this app keeps what it has seen on.
const SEEN: &str = "seen";

/// The bytes a blob is copied in at a time.
const CHUNK: usize = 64 * 1024;

struct Site;

impl wasip3::exports::http::handler::Guest for Site {
    async fn handle(request: Request) -> Result<wasip3::http::types::Response, ErrorCode> {
        let request = http_from_wasi_request(request)?;
        http_into_wasi_response(answer(request.method(), request.uri().path()))
    }
}

impl records::exports::locket::app::handler::Guest for Site {
    async fn handle(handed: Handed) -> Handled {
        let Entry { key, value, blobs } = handed.entry;
        let held = state::get(SEEN, &key).and_then(|held| held.entry.value);
        let mut copies = Vec::new();
        for blob in blobs {
            match copy(blob).await {
                Ok(copy) => copies.push(copy),
                Err(why) => return Handled::Retry(why),
            }
        }
        seen(key, value.as_deref(), held.as_deref(), copies)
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

/// Returns the answer to a record of `key` holding `value`, where `held` is the count `seen`
/// holds for the key: the count one more, naming `copies`. A record that deletes its key is
/// refused.
fn seen(key: Vec<u8>, value: Option<&[u8]>, held: Option<&[u8]>, copies: Vec<Blob>) -> Handled {
    if value.is_none() {
        return Handled::Reject("a record with no value".to_owned());
    }
    let held = held.map_or(Ok(0), |held| String::from_utf8_lossy(held).parse::<u64>());
    let Ok(held) = held else {
        return Handled::Reject("a count that is no number".to_owned());
    };
    let entry = Entry {
        key,
        value: Some((held + 1).to_string().into_bytes()),
        blobs: copies,
    };
    Handled::Done(vec![Output {
        name: SEEN.to_owned(),
        entry,
    }])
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
    let (mut writer, data) = records::wit_stream::new();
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

    /// Returns the outputs of `handled`, which is done.
    fn outputs(handled: Handled) -> Vec<Output> {
        match handled {
            Handled::Done(outputs) => outputs,
            other => panic!("not done: {other:?}"),
        }
    }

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

    // A key seen first counts one, and each record after one more, naming the copies.
    #[test]
    fn counts_each_record_of_a_key() {
        let copies = vec![Blob { hash: vec![1; 32] }];
        let first = outputs(seen(b"page".to_vec(), Some(b"a"), None, Vec::new()));
        assert_eq!(first[0].name, SEEN);
        assert_eq!(first[0].entry.value.as_deref(), Some(&b"1"[..]));
        let next = outputs(seen(b"page".to_vec(), Some(b"b"), Some(b"41"), copies));
        assert_eq!(next[0].entry.value.as_deref(), Some(&b"42"[..]));
        assert_eq!(next[0].entry.blobs.len(), 1);
    }

    // A record that deletes its key, or a count that is no number, is refused.
    #[test]
    fn refuses_what_it_cannot_count() {
        let deleted = seen(b"page".to_vec(), None, None, Vec::new());
        assert!(matches!(deleted, Handled::Reject(_)));
        let garbled = seen(b"page".to_vec(), Some(b"a"), Some(b"many"), Vec::new());
        assert!(matches!(garbled, Handled::Reject(_)));
    }

    #[test]
    fn shouts_letters_alone() {
        let mut chunk = *b"a page, 2.";
        shout(&mut chunk);
        assert_eq!(&chunk, b"A PAGE, 2.");
    }
}
