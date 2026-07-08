//! Fixture-replay: the app's contract, executed. Authored fixture tapes go through the real
//! component on the real host — SQL against an ephemeral postgres running the app's schema —
//! and every observable effect lands in a transcript diffed against the committed one.
//! At-least-once is enforced, not documented: every committed event is redelivered, and the
//! duplicates must leave the tables untouched.

pub mod database;
pub mod fixture;
pub mod messages;
pub mod transcript;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;

use crate::host::{AppHost, Database, Sink, Source, Stdout, Tape, database::Connector};
use crate::manifest::Manifest;
use crate::{consume, host};

/// Replay every fixture under `<app>/tests/fixtures` and diff each transcript; `update`
/// rewrites the committed transcripts instead (reviewed like a schema change).
pub async fn run(app: &Path, component: &Path, update: bool) -> Result<()> {
    let manifest = Manifest::load(app)?;
    let pool = messages::compile(&app.join("interface/messages"))?;
    let scenarios = scenarios(&app.join("tests/fixtures"))?;
    if scenarios.is_empty() {
        bail!("no fixtures: the replay tape is the app's contract, commit at least one");
    }

    // A database role brings the whole kit: the ephemeral server, its schema
    // annex, and the grant the host opens connections under.
    let (server, schema, database) = match &manifest.database {
        Some(role) => {
            let server = database::Ephemeral::start().await?;
            let path = app.join("interface/schema/schema.sql");
            let schema = std::fs::read_to_string(&path).with_context(|| {
                format!("a database role demands its annex: {}", path.display())
            })?;
            let database = Database {
                role: *role,
                connector: Connector::Socket {
                    dir: server.socket.clone(),
                    database: manifest.name.clone(),
                },
            };
            (Some(server), Some(schema), Some(database))
        }
        None => (None, None, None),
    };

    let engine = host::engine()?;
    consume::tick(&engine);
    let tape: Tape = Tape::default();
    let stdout = MemoryOutputPipe::new(1 << 20);
    let host = AppHost::load(
        &engine,
        &Source::Path(component.to_path_buf()),
        Sink::Tape(tape.clone()),
        manifest.produce.clone(),
        database,
        Stdout::Capture(stdout.clone()),
    )?;

    for scenario in scenarios {
        let events = fixture::load(&scenario, pool.as_ref(), &manifest)?;
        // Idempotence is gated, not trusted: a single-delivery pass fixes the
        // baseline end state, then the transcript pass redelivers every
        // committed event — the two table dumps must match.
        let mut baseline = None;
        if let (Some(server), Some(schema)) = (&server, &schema) {
            server.recreate(&manifest.name, schema).await?;
            transcript::replay(&host, &events, &tape, &stdout, pool.as_ref(), false).await?;
            baseline = Some(server.dump(&manifest.name).await?);
            server.recreate(&manifest.name, schema).await?;
        }
        let mut text =
            transcript::replay(&host, &events, &tape, &stdout, pool.as_ref(), true).await?;
        if let Some(server) = &server {
            let dump = server.dump(&manifest.name).await?;
            if baseline.as_deref().is_some_and(|b| b != dump) {
                bail!(
                    "{} is not idempotent — redelivery changed the tables\n\
                     --- single delivery ---\n{}--- with redelivery ---\n{dump}",
                    scenario.display(),
                    baseline.unwrap_or_default(),
                );
            }
            text.push_str(&dump);
        }
        assert_transcript(&scenario.with_extension("transcript"), &text, update)?;
    }
    Ok(())
}

fn scenarios(fixtures: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let entries = std::fs::read_dir(fixtures)
        .with_context(|| format!("reading fixtures {}", fixtures.display()))?;
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "toml") {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

fn assert_transcript(expected: &Path, transcript: &str, update: bool) -> Result<()> {
    if update {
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
