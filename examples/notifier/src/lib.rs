//! `notifier`: mails each proof.
//!
//! It consumes `verify:proofs@1` and publishes one message on `locket:mail@1` for each proof.
//! The message is a function of the event and the settings alone ([`message`]), so an event
//! handed over again publishes the same message. A removal is not handed to a consumer, and so
//! publishes none.
//!
//! Its settings are [`FROM`], the sender's address, and [`TO`], the recipients' addresses
//! separated by commas.

use bindings::exports::locket::messaging::incoming_handler::Guest;
use bindings::wasi::config::store;
use locket::guest::Topic;
use locket::guest::messaging::types;
use locket::mail::Message;
use locket::{Error, Result};
use verify::{Proof, TRANSCRIPTS};

/// The setting that holds the address messages are sent from.
pub const FROM: &str = "from";

/// The setting that holds the addresses messages are sent to, separated by commas.
pub const TO: &str = "to";

/// The component's settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The sender's address.
    pub from: String,
    /// Each recipient's address.
    pub to: Vec<String>,
}

impl Settings {
    /// Returns the settings of the values of [`FROM`] and [`TO`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where a setting is missing, or [`TO`] names no address.
    pub fn parse(from: Option<String>, to: Option<String>) -> Result<Settings> {
        let missing = |name: &str| Error::Reject(format!("no setting `{name}`"));
        let from = from.ok_or_else(|| missing(FROM))?;
        let to: Vec<String> = to
            .ok_or_else(|| missing(TO))?
            .split(',')
            .map(str::trim)
            .filter(|address| !address.is_empty())
            .map(str::to_owned)
            .collect();
        if to.is_empty() {
            return Err(Error::Reject(format!("no address in setting `{TO}`")));
        }
        Ok(Settings { from, to })
    }
}

/// Returns the message that tells the recipients of `settings` of `proof`.
pub fn message(settings: &Settings, proof: &Proof) -> Message {
    let text = format!(
        "{workload} is proved in {steps} steps.\n\n\
         Transcript: {transcript} in {TRANSCRIPTS}\n\
         Asked for by: {requester}\n",
        workload = proof.workload,
        steps = proof.steps,
        transcript = proof.transcript,
        requester = proof.requester,
    );
    Message {
        from: settings.from.clone(),
        to: settings.to.clone(),
        subject: format!("Proof of {}", proof.workload),
        text,
        html: None,
    }
}

/// The component: it exports `locket:messaging/incoming-handler`.
struct Notifier;

impl Guest for Notifier {
    async fn handle(event: types::Message) -> std::result::Result<(), types::Error> {
        let proof: Proof = locket::decode(&event.data())?;
        let settings = Settings::parse(setting(FROM)?, setting(TO)?)?;
        Ok(Topic::<Message>::publish(&message(&settings, &proof)).await?)
    }
}

/// Returns the value of the setting `name`; `None` where it has none.
fn setting(name: &str) -> Result<Option<String>> {
    store::get(name).map_err(|error| match error {
        store::Error::Upstream(message) | store::Error::Io(message) => Error::Retry(message),
    })
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`Notifier`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Notifier;

    wit_bindgen::generate!({
        path: ".",
        world: "verify:notifier-component/notifier",
        with: {
            "locket:messaging/types@0.1.0": ::locket::guest::messaging::types,
            "locket:messaging/producer@0.1.0": ::locket::guest::messaging::producer,
            "wasi:config/store@0.2.0-rc.1": generate,
        },
    });

    export!(Notifier with_types_in self);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        Settings {
            from: "proofs@example.org".into(),
            to: vec!["alice@example.org".into(), "bob@example.org".into()],
        }
    }

    #[test]
    fn the_settings_name_a_sender_and_at_least_one_recipient() {
        let parsed = Settings::parse(
            Some("proofs@example.org".into()),
            Some(" alice@example.org, bob@example.org ,".into()),
        );
        assert_eq!(parsed, Ok(settings()));
        assert!(matches!(
            Settings::parse(None, Some("a@b".into())),
            Err(Error::Reject(_))
        ));
        assert!(matches!(
            Settings::parse(Some("a@b".into()), None),
            Err(Error::Reject(_))
        ));
        let none = Settings::parse(Some("a@b".into()), Some(" , ".into()));
        assert!(matches!(none, Err(Error::Reject(_))));
    }

    #[test]
    fn a_message_is_a_function_of_the_proof_and_the_settings() {
        let proof = Proof {
            workload: "sha-chain".into(),
            steps: 200,
            transcript: "sha-chain.bin".into(),
            requester: "person:alice@example.org".into(),
        };
        let message = message(&settings(), &proof);
        assert_eq!(message.from, "proofs@example.org");
        assert_eq!(message.to, settings().to);
        assert_eq!(message.subject, "Proof of sha-chain");
        expect_test::expect![[r#"
            sha-chain is proved in 200 steps.

            Transcript: sha-chain.bin in verify:transcripts@1
            Asked for by: person:alice@example.org
        "#]]
        .assert_eq(&message.text);
        assert_eq!(super::message(&settings(), &proof), message);
    }
}
