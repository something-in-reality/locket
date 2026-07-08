//! The fixture-replay test (050 §6): replay `tests/fixtures/events.jsonl` through the built
//! component and assert the transcript — per event, what the handler wrote and whether it would
//! commit. Pure, fast, no mesh, no daemon: the component boundary makes the app a function, so the
//! test is a function call. The transcript is the app's behavioral contract.
//!
//! `replay <component.wasm> <fixtures-dir>`; `UPDATE_TRANSCRIPT=1` rewrites `expected.transcript`.

mod host;

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

/// One fixture event — the event-log `Event` shape. The payload is hex so real protobuf bytes
/// stay reviewable in the fixture.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub topic: String,
    pub offset: u64,
    pub timestamp: u64,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(rename = "payload_hex", deserialize_with = "hex_bytes")]
    pub payload: Vec<u8>,
}

fn hex_bytes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
    let s = String::deserialize(d)?;
    hex::decode(&s).map_err(serde::de::Error::custom)
}

fn load(path: &Path) -> Result<Vec<Event>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading fixture {}", path.display()))?;
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).with_context(|| format!("fixture event: {l}")))
        .collect()
}

/// Drive the handler as runtimed would: a resident instance, one call per event, rebuilt after a
/// failure. One attempt per event — retry-then-park is runtimed's policy, not the app's; the
/// transcript records the outcome and `expected.transcript` encodes the expectation.
fn run(component: &Path, events: &[Event]) -> Result<String> {
    let harness = host::Harness::load(component)?;
    let mut instance = harness.instantiate()?;
    let mut transcript = String::new();
    let mut written = 0;
    for (i, event) in events.iter().enumerate() {
        let outcome = instance.deliver(event);
        writeln!(
            transcript,
            "--- events[{i}] offset={} timestamp={}",
            event.offset, event.timestamp
        )?;
        let stdout = harness.stdout();
        transcript.push_str(&String::from_utf8_lossy(&stdout[written..]));
        written = stdout.len();
        match outcome {
            host::Outcome::Ok => transcript.push_str("ok\n"),
            host::Outcome::Failed(e) => {
                writeln!(transcript, "err: {e}")?;
                instance = harness.instantiate()?;
            }
        }
    }
    Ok(transcript)
}

/// The assertion seam. The template asserts the whole transcript against the expected transcript; a
/// real app extends this — decode what the fixture projects and assert rows, emitted events, blobs.
fn assert_transcript(expected: &Path, transcript: &str) -> Result<()> {
    if std::env::var_os("UPDATE_TRANSCRIPT").is_some() {
        std::fs::write(expected, transcript)
            .with_context(|| format!("writing {}", expected.display()))?;
        println!("transcript: updated {}", expected.display());
        return Ok(());
    }
    let want = std::fs::read_to_string(expected)
        .with_context(|| format!("reading expected transcript {}", expected.display()))?;
    if transcript != want {
        bail!(
            "transcript diverged from {}\n--- expected ---\n{want}--- actual ---\n{transcript}",
            expected.display()
        );
    }
    println!("transcript: matches {}", expected.display());
    Ok(())
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let (Some(component), Some(fixtures)) = (args.next(), args.next()) else {
        bail!("usage: replay <component.wasm> <fixtures-dir>");
    };
    let fixtures = Path::new(&fixtures);
    let events = load(&fixtures.join("events.jsonl"))?;
    let transcript = run(Path::new(&component), &events)?;
    assert_transcript(&fixtures.join("expected.transcript"), &transcript)
}
