//! `notifier`: mails each new proof.
//!
//! It consumes `verify:proofs@1`, its replicas one consumer group, and sends each proof as a
//! message through `locket:mail@1`; a removal sends nothing. The message is a function of the
//! event and the settings alone, so an event taken again sends the same message: the handler is
//! idempotent. A failed send is the event's result: retried where the mail's handler may take it
//! later, and recorded on the dead-letter topic where it refuses it.
//!
//! Its settings are [`FROM`], the sender's address, and [`TO`], the recipients' addresses
//! separated by commas.

use locket::mail::Message;
use locket::{Client as _, Error, Record, Result, config};
use verify::proofs::Proof;

locket::component! {
    "verify:proofs/consumer" => notify,
}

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

/// Mails the proof `record` holds.
async fn notify(record: Record<Proof>) -> Result<()> {
    let Some(proof) = record.value else {
        return Ok(());
    };
    let settings = Settings::parse(config::get(FROM)?, config::get(TO)?)?;
    WORLD.send(&message(&settings, &proof)).await
}

/// Returns the message that tells the recipients of `settings` of `proof`.
pub fn message(settings: &Settings, proof: &Proof) -> Message {
    let text = format!(
        "{workload} is proved in {steps} steps.\n\n\
         Transcript: blob {hash} ({size} bytes)\n\
         Asked for by: {requester}\n",
        workload = proof.workload,
        steps = proof.steps,
        hash = proof.transcript.hash,
        size = proof.transcript.size,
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

#[cfg(test)]
mod tests {
    use locket::{Blob, Hash, Principal};

    use super::*;

    fn settings() -> Settings {
        Settings {
            from: "proofs@example.org".into(),
            to: vec!["alice@example.org".into(), "bob@example.org".into()],
        }
    }

    #[test]
    fn reads_its_sender_and_recipients() {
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
        assert!(matches!(
            Settings::parse(Some("a@b".into()), Some(" , ".into())),
            Err(Error::Reject(_))
        ));
    }

    #[test]
    fn a_message_tells_of_the_proof_and_is_the_same_each_time() {
        let proof = Proof {
            workload: "sha-chain".into(),
            steps: 200,
            transcript: Blob {
                hash: Hash::of(b"t"),
                size: 128,
                media_type: verify::proofs::TRANSCRIPT.into(),
            },
            requester: Principal::Person("alice@example.org".into()),
        };
        let message = message(&settings(), &proof);
        assert_eq!(message.subject, "Proof of sha-chain");
        assert_eq!(message.to, settings().to);
        assert!(message.text.contains("sha-chain is proved in 200 steps."));
        assert!(message.text.contains(&Hash::of(b"t").to_string()));
        assert!(message.text.contains("person:alice@example.org"));
        assert_eq!(super::message(&settings(), &proof), message);
    }
}
