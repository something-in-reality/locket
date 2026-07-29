//! The replay's input: one TOML file per scenario under `tests/fixtures`, events authored as
//! prototext (bytes derived from the messages annex) or raw hex for the poison cases. Offsets
//! derive from position; an explicit offset expresses redelivery.

use std::path::Path;

use anyhow::{Context, Result, bail};
use prost_reflect::DescriptorPool;
use serde::Deserialize;

use super::messages;
use crate::manifest::Manifest;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    #[serde(default, rename = "event")]
    events: Vec<Authored>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Authored {
    topic: String,
    /// The protobuf message name `text` encodes to; rides the event as its content type.
    #[serde(rename = "type")]
    r#type: Option<String>,
    /// The payload in prototext.
    text: Option<String>,
    /// The payload as literal hex bytes — the escape for events no message declares.
    raw: Option<String>,
    /// Explicit offset: authoring a duplicate replays at-least-once redelivery.
    offset: Option<u64>,
    timestamp: Option<u64>,
}

pub fn load(
    path: &Path,
    pool: Option<&DescriptorPool>,
    manifest: &Manifest,
) -> Result<Vec<belmont_log::Event>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading fixture {}", path.display()))?;
    let scenario: Scenario =
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    if scenario.events.is_empty() {
        bail!(
            "{}: a fixture without events proves nothing",
            path.display()
        );
    }

    let mut events = Vec::new();
    let mut next: std::collections::HashMap<&str, u64> = std::collections::HashMap::new();
    for (i, authored) in scenario.events.iter().enumerate() {
        let context = || format!("{} event {i}", path.display());
        if !manifest.consume.contains(&authored.topic) {
            bail!(
                "{}: topic `{}` is not consumed by the manifest",
                context(),
                authored.topic
            );
        }
        let (payload, content_type) = match (&authored.text, &authored.raw) {
            (Some(text), None) => {
                let name = authored
                    .r#type
                    .as_deref()
                    .with_context(|| format!("{}: prototext needs `type`", context()))?;
                let pool = pool.with_context(|| {
                    format!("{}: no interface/messages to encode with", context())
                })?;
                let descriptor = messages::descriptor(pool, name).with_context(context)?;
                let payload = messages::encode(descriptor, text).with_context(context)?;
                (payload, Some(messages::content_type(name)))
            }
            (None, Some(raw)) => {
                let payload = hex::decode(raw).with_context(context)?;
                (
                    payload,
                    authored.r#type.as_deref().map(messages::content_type),
                )
            }
            _ => bail!("{}: exactly one of `text` or `raw`", context()),
        };
        // Derived offsets count up per topic; an explicit one (a redelivery) leaves the
        // sequence where it was.
        let counter = next.entry(&authored.topic).or_insert(0);
        let offset = match authored.offset {
            Some(explicit) => explicit,
            None => {
                let derived = *counter;
                *counter += 1;
                derived
            }
        };
        events.push(belmont_log::Event {
            topic: authored.topic.clone(),
            offset,
            timestamp: authored.timestamp.unwrap_or(0),
            payload,
            content_type,
        });
    }
    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> Manifest {
        toml::from_str("name = \"x\"\nconsume = [\"readings\"]").unwrap()
    }

    #[test]
    fn offsets_derive_from_position_per_topic() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.toml");
        std::fs::write(
            &path,
            r#"
            [[event]]
            topic = "readings"
            raw = "00"

            [[event]]
            topic = "readings"
            raw = "01"

            [[event]]
            topic = "readings"
            raw = "00"
            offset = 0
            "#,
        )
        .unwrap();
        let events = load(&path, None, &manifest()).unwrap();
        assert_eq!(
            events.iter().map(|e| e.offset).collect::<Vec<_>>(),
            [0, 1, 0]
        );
    }

    #[test]
    fn an_unconsumed_topic_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.toml");
        std::fs::write(&path, "[[event]]\ntopic = \"other\"\nraw = \"00\"").unwrap();
        assert!(load(&path, None, &manifest()).is_err());
    }

    #[test]
    fn prototext_without_messages_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.toml");
        std::fs::write(
            &path,
            "[[event]]\ntopic = \"readings\"\ntype = \"a.B\"\ntext = \"x: 1\"",
        )
        .unwrap();
        assert!(load(&path, None, &manifest()).is_err());
    }
}
