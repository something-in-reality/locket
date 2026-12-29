//! Sends an email when a host has returned to its previous system.

wit_bindgen::generate!({ generate_all });

use exports::locket::events::on_switched::{Guest, Meta, Switched};
use futures::join;
use locket::{
    events::{request::Request, switched::Outcome},
    log::blob,
};
use serde_json::json;

struct Alerts;

export!(Alerts);

impl Guest for Alerts {
    async fn handle(event: Meta, value: Option<Switched>) {
        if let Some(Switched { outcome: Outcome::CameBack(reason), .. }) = value {
            let email = json!({
                "from": "Locket <alerts@example.org>",
                "to": to::get(),
                "subject": format!("{} has returned to its previous system", event.id),
                "text": reason,
            });
            let (mut writer, contents) = wit_stream::new();
            let write = async move { writer.write_all(email.to_string().into()).await };
            let (body, _) = join!(blob::store(contents), write);
            let request = Request {
                method: "POST".into(),
                path: "/emails".into(),
                headers: vec![("Content-Type".into(), "application/json".into())],
                body,
            };
            resend::send(&event.id, &request);
        }
    }
}
