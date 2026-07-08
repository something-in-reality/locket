//! Fixture-replay: the app's contract, executed. Authored fixture tapes go through the real
//! component on the real host — SQL against an ephemeral postgres running the app's schema —
//! and every observable effect lands in a transcript diffed against the committed one.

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

    let server = match manifest.database {
        Some(_) => Some(database::Ephemeral::start().await?),
        None => None,
    };
    let schema = match manifest.database {
        Some(_) => {
            let path = app.join("interface/schema/schema.sql");
            Some(std::fs::read_to_string(&path).with_context(|| {
                format!("a database role demands its annex: {}", path.display())
            })?)
        }
        None => None,
    };

    let engine = host::engine()?;
    consume::tick(&engine);
    let tape: Tape = Tape::default();
    let stdout = MemoryOutputPipe::new(1 << 20);
    let database = match (&manifest.database, &server) {
        (Some(role), Some(server)) => Some(Database {
            role: *role,
            connector: Connector::Socket {
                dir: server.socket.clone(),
                database: manifest.name.clone(),
            },
        }),
        _ => None,
    };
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
        if let (Some(server), Some(schema)) = (&server, &schema) {
            server.recreate(&manifest.name, schema).await?;
        }
        let mut text = transcript::replay(&host, &events, &tape, &stdout, pool.as_ref()).await?;
        if let Some(server) = &server {
            text.push_str(&server.dump(&manifest.name).await?);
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
