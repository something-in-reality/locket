//! `resend`: sends each message of `locket:mail@1` through a Resend account.
//!
//! It consumes `locket:mail@1` and sends each message with Resend's API ([`request`]), through
//! `wasi:http/client` granted [`HOST`] alone, with its setting [`TOKEN`], a Resend API key that
//! may send. Each request carries an idempotency key that is a function of the event
//! ([`idempotency`]), so a message handed over again is sent once. A failure Resend may clear is
//! [`Error::Retry`]; one it will not is [`Error::Reject`] ([`outcome`]).

use bindings::exports::locket::messaging::incoming_handler::Guest;
use bindings::wasi::config::store;
use bytes::Bytes;
use http::{Method, StatusCode, header};
use http_body_util::{BodyExt as _, Full, Limited};
use locket::guest::messaging::types;
use locket::mail::Message;
use locket::{Error, Result};
use serde::{Deserialize, Serialize};
use wasip3::http::client;
use wasip3::http::types::ErrorCode;
use wasip3::http_compat::{http_from_wasi_response, http_into_wasi_request};

/// The host of Resend's API: the one `wasi:http/client` is granted.
pub const HOST: &str = "api.resend.com";

/// Where an email is sent.
pub const EMAILS: &str = "https://api.resend.com/emails";

/// The setting that holds the account's API key.
pub const TOKEN: &str = "token";

/// The longest response body read, in bytes.
const LIMIT: usize = 64 * 1024;

/// An email, as Resend takes it.
#[derive(Debug, Serialize)]
struct Email<'a> {
    from: &'a str,
    to: &'a [String],
    subject: &'a str,
    text: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    html: Option<&'a str>,
}

/// Resend's error.
#[derive(Debug, Deserialize)]
struct Refusal {
    name: Option<String>,
    message: String,
}

/// Returns the idempotency key of the event of `topic` whose message metadata is `metadata`, in
/// the locket named `locket`: `<locket>/<topic>/<offset>`.
///
/// # Errors
///
/// Returns [`Error::Reject`] where the event names no topic or no offset.
pub fn idempotency(
    locket: &str,
    topic: Option<&str>,
    metadata: &[(String, String)],
) -> Result<String> {
    let topic = topic.ok_or_else(|| Error::Reject("the event names no topic".into()))?;
    let offset = metadata
        .iter()
        .find(|(name, _)| name == "offset")
        .map(|(_, offset)| offset)
        .ok_or_else(|| Error::Reject("the event names no offset".into()))?;
    Ok(format!("{locket}/{topic}/{offset}"))
}

/// Returns the request that sends `message` with the API key `token`, once for the idempotency
/// key `key`.
///
/// # Errors
///
/// Returns [`Error::Reject`] where `token` or `key` cannot be a header's value.
pub fn request(token: &str, key: &str, message: &Message) -> Result<http::Request<Full<Bytes>>> {
    let email = Email {
        from: &message.from,
        to: &message.to,
        subject: &message.subject,
        text: &message.text,
        html: message.html.as_deref(),
    };
    let body = serde_json::to_vec(&email).expect("an email encodes as JSON");
    http::Request::builder()
        .method(Method::POST)
        .uri(EMAILS)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::USER_AGENT, "locket")
        .header("idempotency-key", key)
        .body(Full::new(Bytes::from(body)))
        .map_err(|_| Error::Reject(format!("invalid setting `{TOKEN}`")))
}

/// Returns what Resend's answer of `status` and `body` means: sent, a failure it may clear
/// (`429`, `5xx`, and a request with the same idempotency key in flight), or one it will not.
///
/// # Errors
///
/// Returns [`Error::Retry`] or [`Error::Reject`], with Resend's error as `<name>: <message>`.
pub fn outcome(status: StatusCode, body: &[u8]) -> Result<()> {
    if status.is_success() {
        return Ok(());
    }
    let refusal: Option<Refusal> = serde_json::from_slice(body).ok();
    let name = refusal.as_ref().and_then(|refusal| refusal.name.as_deref());
    let reason = match &refusal {
        Some(Refusal {
            name: Some(name),
            message,
        }) => format!("{status}: {name}: {message}"),
        Some(Refusal {
            name: None,
            message,
        }) => format!("{status}: {message}"),
        None => status.to_string(),
    };
    let transient = status == StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
        || name == Some("concurrent_idempotent_requests");
    Err(if transient {
        Error::Retry(reason)
    } else {
        Error::Reject(reason)
    })
}

/// Returns the error of a request `wasi:http/client` did not send: refused where the host is not
/// granted, and to be sent again otherwise.
pub fn unsent(code: &ErrorCode) -> Error {
    match code {
        ErrorCode::HttpRequestDenied => Error::Reject(format!("`{HOST}` is not granted")),
        code => Error::Retry(format!("not sent: {code:?}")),
    }
}

/// The component: it exports `locket:messaging/incoming-handler`.
struct Resend;

impl Guest for Resend {
    async fn handle(event: types::Message) -> std::result::Result<(), types::Error> {
        Ok(send(&event).await?)
    }
}

/// Sends the message `event` holds.
async fn send(event: &types::Message) -> Result<()> {
    let message: Message = locket::decode(&event.data())?;
    let locket = setting(locket::setting::LOCKET)?;
    let metadata = event.metadata().unwrap_or_default();
    let key = idempotency(&locket, event.topic().as_deref(), &metadata)?;
    let request = request(&setting(TOKEN)?, &key, &message)?;
    let request = http_into_wasi_request(request).map_err(|code| unsent(&code))?;
    let response = client::send(request).await.map_err(|code| unsent(&code))?;
    let response = http_from_wasi_response(response).map_err(|code| unsent(&code))?;
    let status = response.status();
    let body = Limited::new(response.into_body(), LIMIT).collect().await;
    let body = body.map(|body| body.to_bytes()).unwrap_or_default();
    outcome(status, &body)
}

/// Returns the setting `name`.
fn setting(name: &str) -> Result<String> {
    let value = store::get(name).map_err(|error| match error {
        store::Error::Upstream(message) | store::Error::Io(message) => Error::Retry(message),
    })?;
    value.ok_or_else(|| Error::Reject(format!("no setting `{name}`")))
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`Resend`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Resend;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:resend-component/resend",
        with: {
            "locket:messaging/types@0.1.0": ::locket::guest::messaging::types,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:http/client@0.3.2": ::wasip3::http::client,
            "wasi:config/store@0.2.0-rc.1": generate,
        },
    });

    export!(Resend with_types_in self);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message() -> Message {
        Message {
            from: "sign-in@example.org".into(),
            to: vec!["alice@example.org".into()],
            subject: "Sign in to example.org".into(),
            text: "https://sign-in.example.org/link?token=t".into(),
            html: None,
        }
    }

    #[test]
    fn an_email_is_resend_s_json_with_the_key_and_the_idempotency_key() {
        let request = request("re_test", "test/locket:mail@1/7", &message()).expect("a request");
        assert_eq!(request.method(), Method::POST);
        assert_eq!(request.uri(), EMAILS);
        assert_eq!(request.uri().host(), Some(HOST));
        assert_eq!(request.headers()[header::AUTHORIZATION], "Bearer re_test");
        assert_eq!(request.headers()["idempotency-key"], "test/locket:mail@1/7");
        let body = whole(request.into_body());
        let body: serde_json::Value = serde_json::from_slice(&body).expect("JSON");
        assert_eq!(
            body,
            serde_json::json!({
                "from": "sign-in@example.org",
                "to": ["alice@example.org"],
                "subject": "Sign in to example.org",
                "text": "https://sign-in.example.org/link?token=t",
            })
        );
    }

    #[test]
    fn a_token_that_is_no_header_value_is_refused() {
        let refused = request("re\ntest", "k", &message());
        assert!(matches!(refused, Err(Error::Reject(_))));
    }

    #[test]
    fn the_idempotency_key_is_the_locket_the_topic_and_the_offset() {
        let metadata = [
            ("offset".to_owned(), "7".to_owned()),
            ("author".to_owned(), "authentication".to_owned()),
        ];
        assert_eq!(
            idempotency("test", Some("locket:mail@1"), &metadata),
            Ok("test/locket:mail@1/7".into())
        );
        assert!(matches!(
            idempotency("test", None, &metadata),
            Err(Error::Reject(_))
        ));
        assert!(matches!(
            idempotency("test", Some("locket:mail@1"), &[]),
            Err(Error::Reject(_))
        ));
    }

    // Resend's errors as its documentation states them.
    #[test]
    fn a_failure_resend_may_clear_is_retried_and_any_other_refused() {
        assert_eq!(outcome(StatusCode::OK, br#"{"id":"4ef9"}"#), Ok(()));
        let limited =
            br#"{"statusCode":429,"message":"Too many requests.","name":"rate_limit_exceeded"}"#;
        assert!(matches!(
            outcome(StatusCode::TOO_MANY_REQUESTS, limited),
            Err(Error::Retry(_))
        ));
        assert!(matches!(
            outcome(StatusCode::INTERNAL_SERVER_ERROR, b""),
            Err(Error::Retry(_))
        ));
        let concurrent = br#"{"statusCode":409,"message":"Same key in flight.","name":"concurrent_idempotent_requests"}"#;
        assert!(matches!(
            outcome(StatusCode::CONFLICT, concurrent),
            Err(Error::Retry(_))
        ));
        let invalid =
            br#"{"statusCode":422,"message":"Invalid `to` field.","name":"validation_error"}"#;
        assert_eq!(
            outcome(StatusCode::UNPROCESSABLE_ENTITY, invalid),
            Err(Error::Reject(
                "422 Unprocessable Entity: validation_error: Invalid `to` field.".into()
            ))
        );
        assert!(matches!(
            outcome(StatusCode::FORBIDDEN, b"<html>"),
            Err(Error::Reject(_))
        ));
    }

    #[test]
    fn a_request_to_a_host_not_granted_is_refused_and_any_other_unsent_one_retried() {
        assert!(matches!(
            unsent(&ErrorCode::HttpRequestDenied),
            Error::Reject(_)
        ));
        assert!(matches!(
            unsent(&ErrorCode::ConnectionRefused),
            Error::Retry(_)
        ));
    }

    /// Returns the bytes of `body`, which holds them whole.
    fn whole(body: Full<Bytes>) -> Bytes {
        use http_body::Body as _;
        let mut body = std::pin::pin!(body);
        let waker = std::task::Waker::noop();
        let mut context = std::task::Context::from_waker(waker);
        match body.as_mut().poll_frame(&mut context) {
            std::task::Poll::Ready(Some(Ok(frame))) => frame.into_data().unwrap_or_default(),
            _ => Bytes::new(),
        }
    }
}
