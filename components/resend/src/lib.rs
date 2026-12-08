//! `resend`: sends each message of `locket:mail@1` through a Resend account.
//!
//! It consumes `locket:mail@1` and sends each message with Resend's API ([`request`]), through
//! `wasi:http/client` granted [`HOST`] alone, with its setting [`TOKEN`], a Resend API key that
//! may send. Each request carries an idempotency key that is a function of the event
//! ([`idempotency`]), so a message handed over again is sent once. A failure Resend may clear is
//! [`Error::Retry`]; one it will not is [`Error::Reject`] ([`outcome`]).

use bindings::exports::locket::messaging::incoming_handler::Guest;
use bytes::Bytes;
use http::header::HeaderValue;
use http::{Method, Request};
use locket::guest::http::{self as client, Answer, Reason};
use locket::guest::messaging::types;
use locket::guest::setting;
use locket::mail::Message;
use locket::{Error, Result};
use serde::{Deserialize, Serialize};

/// The host of Resend's API: the one `wasi:http/client` is granted.
pub const HOST: &str = "api.resend.com";

/// Where an email is sent.
pub const EMAILS: &str = "https://api.resend.com/emails";

/// The setting that holds the account's API key.
pub const TOKEN: &str = "token";

/// The header of the key under which Resend sends a request once.
pub const IDEMPOTENCY_KEY: &str = "idempotency-key";

/// Resend's error that a request of the same idempotency key is in flight.
const CONCURRENT: &str = "concurrent_idempotent_requests";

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
pub fn request(token: &str, key: &str, message: &Message) -> Result<Request<Bytes>> {
    let email = Email {
        from: &message.from,
        to: &message.to,
        subject: &message.subject,
        text: &message.text,
        html: message.html.as_deref(),
    };
    let mut request = client::request(Method::POST, EMAILS, token, client::json(&email))?;
    let key = HeaderValue::try_from(key)
        .map_err(|_| Error::Reject(format!("invalid idempotency key `{key}`")))?;
    request.headers_mut().insert(IDEMPOTENCY_KEY, key);
    Ok(request)
}

/// Returns what Resend's `answer` means: sent, a failure it may clear (`429`, `5xx`, and a
/// request with the same idempotency key in flight), or one it will not.
///
/// # Errors
///
/// Returns [`Error::Retry`] or [`Error::Reject`], with Resend's error as `<name>: <message>`.
pub fn outcome(answer: Answer) -> Result<()> {
    answer.success(reason).map(drop)
}

/// Returns the reason Resend's error `body` states: transient where a request of the same
/// idempotency key is in flight.
fn reason(body: &[u8]) -> Option<Reason> {
    let Refusal { name, message } = serde_json::from_slice(body).ok()?;
    Some(Reason {
        transient: name.as_deref() == Some(CONCURRENT),
        message: match name {
            Some(name) => format!("{name}: {message}"),
            None => message,
        },
    })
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
    let locket: String = setting(locket::setting::LOCKET)?;
    let metadata = event.metadata().unwrap_or_default();
    let key = idempotency(&locket, event.topic().as_deref(), &metadata)?;
    let request = request(&setting::<String>(TOKEN)?, &key, &message)?;
    outcome(client::send(request).await?)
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
            "wasi:config/store@0.2.0-rc.1": ::locket::guest::config::store,
        },
    });

    export!(Resend with_types_in self);
}

#[cfg(test)]
mod tests {
    use http::{HeaderMap, StatusCode, header};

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

    fn answer(status: StatusCode, body: &'static [u8]) -> Answer {
        Answer {
            host: HOST.into(),
            status,
            headers: HeaderMap::new(),
            body: Bytes::from_static(body),
        }
    }

    #[test]
    fn an_email_is_resend_s_json_with_the_key_and_the_idempotency_key() {
        let request = request("re_test", "test/locket:mail@1/7", &message()).expect("a request");
        assert_eq!(request.method(), Method::POST);
        assert_eq!(request.uri(), EMAILS);
        assert_eq!(request.uri().host(), Some(HOST));
        assert_eq!(request.headers()[header::AUTHORIZATION], "Bearer re_test");
        assert_eq!(request.headers()[IDEMPOTENCY_KEY], "test/locket:mail@1/7");
        let body: serde_json::Value = serde_json::from_slice(request.body()).expect("JSON");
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
        assert_eq!(outcome(answer(StatusCode::OK, br#"{"id":"4ef9"}"#)), Ok(()));
        let limited =
            br#"{"statusCode":429,"message":"Too many requests.","name":"rate_limit_exceeded"}"#;
        assert!(matches!(
            outcome(answer(StatusCode::TOO_MANY_REQUESTS, limited)),
            Err(Error::Retry(_))
        ));
        assert!(matches!(
            outcome(answer(StatusCode::INTERNAL_SERVER_ERROR, b"")),
            Err(Error::Retry(_))
        ));
        let concurrent = br#"{"statusCode":409,"message":"Same key in flight.","name":"concurrent_idempotent_requests"}"#;
        assert!(matches!(
            outcome(answer(StatusCode::CONFLICT, concurrent)),
            Err(Error::Retry(_))
        ));
        let invalid =
            br#"{"statusCode":422,"message":"Invalid `to` field.","name":"validation_error"}"#;
        assert_eq!(
            outcome(answer(StatusCode::UNPROCESSABLE_ENTITY, invalid)),
            Err(Error::Reject(
                "api.resend.com answered 422: validation_error: Invalid `to` field.".into()
            ))
        );
        assert!(matches!(
            outcome(answer(StatusCode::FORBIDDEN, b"<html>")),
            Err(Error::Reject(_))
        ));
    }
}
