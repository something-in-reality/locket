//! Sends an email when a host has returned to its previous system.

wit_bindgen::generate!({ generate_all });

use exports::locket::events::on_switched::{Guest, Meta, Switched};
use locket::events::{request::Request, switched::Outcome};
use serde_json::json;

struct Alerts;

export!(Alerts);

impl Guest for Alerts {
    async fn handle(event: Meta, value: Option<Switched>) {
        if let Some(Switched { outcome: Outcome::CameBack(reason), .. }) = value {
            resend::send(&event.id, &email(&to::get(), &event.id, &reason));
        }
    }
}

fn email(to: &str, host: &str, reason: &str) -> Request {
    let email = json!({
        "from": "Locket <alerts@example.org>",
        "to": to,
        "subject": format!("{host} has returned to its previous system"),
        "text": reason,
    });
    Request {
        method: "POST".into(),
        path: "/emails".into(),
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: email.to_string().into(),
    }
}
