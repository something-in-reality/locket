//! The runner's test app: a counter and a list kept in `wasi:keyvalue`, answered over
//! `wasi:http`, and a watcher deriving a second bucket from the list.
//!
//! | Request | Answer |
//! |---|---|
//! | `GET /` | `count: <n>`, then each item of the list, a line each |
//! | `POST /` | Adds the body to the list as item `<n>` and answers the new count |
//! | `GET /derived` | `seen: <n>`, the items the watcher handled, then each derived item |
//!
//! The counter and the list are in the app's own bucket, `""`. The watcher is handed each entry
//! of that bucket; for an item it sets the item shouted in the bucket `derived` and counts it
//! there as `seen`. The logic is plain functions, which `cargo test` tests on this machine's own
//! target; the exports move values between them and the host.

use http::{Method, Response, StatusCode};
use http_body_util::BodyExt as _;
use wasip3::http::types::{ErrorCode, Request};
use wasip3::http_compat::{http_from_wasi_request, http_into_wasi_response};

use bindings::exports::wasi::keyvalue::watcher;
use bindings::wasi::keyvalue::{atomics, store};

/// The bindings of `wit/world.wit`.
mod bindings {
    wit_bindgen::generate!({ path: "wit", world: "app", generate_all });
}

wasip3::http::service::export!(App);
bindings::export!(App with_types_in bindings);

/// The app's own bucket, holding the counter and the list.
const STATE: &str = "";

/// The bucket the watcher derives from the list.
const DERIVED: &str = "derived";

/// The key of the counter in both buckets.
const COUNT: &str = "count";

/// The key of the count of items the watcher handled.
const SEEN: &str = "seen";

/// The start of each item's key.
const ITEM: &str = "item/";

struct App;

impl wasip3::exports::http::handler::Guest for App {
    async fn handle(request: Request) -> Result<wasip3::http::types::Response, ErrorCode> {
        let request = http_from_wasi_request(request)?;
        let (parts, body) = request.into_parts();
        let body = match body.collect().await {
            Ok(body) => body.to_bytes(),
            Err(_) => return http_into_wasi_response(status(StatusCode::BAD_REQUEST)),
        };
        let response = match (&parts.method, parts.uri.path()) {
            (&Method::GET, "/") => listed(STATE, COUNT),
            (&Method::POST, "/") => added(&String::from_utf8_lossy(&body)),
            (&Method::GET, "/derived") => listed(DERIVED, SEEN),
            _ => Ok(status(StatusCode::NOT_FOUND)),
        };
        http_into_wasi_response(response.unwrap_or_else(|error| {
            let mut response = Response::new(format!("{error:?}\n"));
            *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
            response
        }))
    }
}

impl watcher::Guest for App {
    fn on_set(_: store::Bucket, key: String, value: Vec<u8>) {
        let Some(item) = key.strip_prefix(ITEM) else {
            return;
        };
        let derived = store::open(DERIVED).expect("the derived bucket");
        let shouted = shout(&String::from_utf8_lossy(&value));
        derived
            .set(&format!("{ITEM}{item}"), shouted.as_bytes())
            .expect("the derived item is set");
        atomics::increment(&derived, SEEN, 1).expect("the count is incremented");
    }

    fn on_delete(_: store::Bucket, key: String) {
        if key.starts_with(ITEM) {
            let derived = store::open(DERIVED).expect("the derived bucket");
            derived.delete(&key).expect("the derived item is deleted");
        }
    }
}

/// Adds `text` to the list as the next item, and answers the new count.
fn added(text: &str) -> Result<Response<String>, store::Error> {
    let bucket = store::open(STATE)?;
    let count = atomics::increment(&bucket, COUNT, 1)?;
    bucket.set(&key(count), text.as_bytes())?;
    Ok(Response::new(format!("{count}\n")))
}

/// Answers the count at `count` in `bucket`, then each of its items.
fn listed(bucket: &str, count: &str) -> Result<Response<String>, store::Error> {
    let bucket = store::open(bucket)?;
    let number = bucket
        .get(count)?
        .map(|value| String::from_utf8_lossy(&value).into_owned());
    let mut items = Vec::new();
    let mut cursor = None;
    loop {
        let page = bucket.list_keys(cursor)?;
        for key in page.keys.into_iter().filter(|key| key.starts_with(ITEM)) {
            if let Some(value) = bucket.get(&key)? {
                items.push(String::from_utf8_lossy(&value).into_owned());
            }
        }
        cursor = page.cursor;
        if cursor.is_none() {
            break;
        }
    }
    Ok(Response::new(render(count, number.as_deref(), &items)))
}

/// Returns the key of item `number`, ordered as the numbers are.
fn key(number: u64) -> String {
    format!("{ITEM}{number:020}")
}

/// Returns the answer listing `items` beneath the count `name`, `0` when unset.
fn render(name: &str, count: Option<&str>, items: &[String]) -> String {
    let mut text = format!("{name}: {}\n", count.unwrap_or("0"));
    for item in items {
        text.push_str(item);
        text.push('\n');
    }
    text
}

/// Returns `text` shouted: its ASCII letters upper-cased.
fn shout(text: &str) -> String {
    text.to_ascii_uppercase()
}

/// Returns an empty response of `status`.
fn status(status: StatusCode) -> Response<String> {
    let mut response = Response::new(String::new());
    *response.status_mut() = status;
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    // Item keys order as their numbers; the listing puts the count first and `0` for none.
    #[test]
    fn lists_in_order() {
        assert!(key(9) < key(10));
        let items = [String::from("one"), String::from("two")];
        assert_eq!(render(COUNT, Some("2"), &items), "count: 2\none\ntwo\n");
        assert_eq!(render(SEEN, None, &[]), "seen: 0\n");
        assert_eq!(shout("a page, 2."), "A PAGE, 2.");
    }
}
