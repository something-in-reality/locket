//! Resend's API, as far as sending an email.

use http::Method;
use locket::mail::Message;
use provider::Failure;
use serde::{Deserialize, Serialize};

/// Where an email is sent.
const EMAILS: &str = "https://api.resend.com/emails";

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

/// Returns the request that sends `message`, with the API key `token`.
pub(crate) fn request(token: &str, message: &Message) -> Result<http::Request<bytes::Bytes>, Failure> {
    let email = Email {
        from: &message.from,
        to: &message.to,
        subject: &message.subject,
        text: &message.text,
        html: message.html.as_deref(),
    };
    provider::http::request(Method::POST, EMAILS, token, provider::http::json(&email))
}

/// Returns the message of Resend's error `body`: `<name>: <message>`.
pub(crate) fn message(body: &[u8]) -> Option<String> {
    let refusal: Refusal = serde_json::from_slice(body).ok()?;
    Some(match refusal.name {
        Some(name) => format!("{name}: {}", refusal.message),
        None => refusal.message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_email_is_resends_json() {
        let message = Message {
            from: "locket@example.org".into(),
            to: vec!["alice@example.org".into()],
            subject: "Sign in".into(),
            text: "123456".into(),
            html: None,
        };
        let request = request("re_test", &message).expect("a request");
        assert_eq!(request.uri(), EMAILS);
        assert_eq!(request.headers()["authorization"], "Bearer re_test");
        let body: serde_json::Value = serde_json::from_slice(request.body()).expect("JSON");
        assert_eq!(
            body,
            serde_json::json!({
                "from": "locket@example.org",
                "to": ["alice@example.org"],
                "subject": "Sign in",
                "text": "123456",
            })
        );
    }

    // Recorded from Resend's documentation of its errors.
    #[test]
    fn an_error_reads_as_its_name_and_message() {
        let body = br#"{"statusCode":422,"message":"Invalid `to` field.","name":"validation_error"}"#;
        assert_eq!(message(body).as_deref(), Some("validation_error: Invalid `to` field."));
        assert_eq!(message(b"<html>"), None);
    }
}
