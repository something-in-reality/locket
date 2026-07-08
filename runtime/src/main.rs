//! `012-runtime`: read one config, host every placed app on this box, commit on Ok — forever.
//! A parked app degrades the unit visibly; it never takes a neighbour down.

use std::io::IsTerminal;
use std::path::Path;

use anyhow::{Context, Result};
use runtime::config::Config;
use runtime::consume::{self, Outcome};
use runtime::host::{self, AppHost, Database, Sink, Source, Stdout};

#[tokio::main]
async fn main() -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::builder()
        .with_default_directive(tracing::level_filters::LevelFilter::INFO.into())
        .from_env_lossy();
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .without_time()
        .init();

    let path = std::env::args_os()
        .nth(1)
        .context("usage: 012-runtime <config.toml>")?;
    let cfg = Config::load(Path::new(&path))?;

    let log = event_log::Log::open(&cfg.log)
        .await
        .with_context(|| format!("open log at {}", cfg.log))?;
    let engine = host::engine()?;
    consume::tick(&engine);

    let mut loops = Vec::new();
    for app in cfg.apps {
        let database = app.database.map(|role| Database {
            role,
            connector: runtime::host::database::Connector::Cluster {
                host: cfg.database.host.clone(),
                port: cfg.database.port,
                secrets: cfg.database.secrets.clone(),
                app: app.name.clone(),
            },
        });
        let host = AppHost::load(
            &engine,
            &Source::Path(app.component),
            Sink::Log(log.clone()),
            app.produce,
            database,
            Stdout::Inherit,
        )
        .with_context(|| format!("loading app {}", app.name))?;
        let log = log.clone();
        tracing::info!(app = %app.name, topics = ?app.consume, "app up");
        loops.push(tokio::spawn(async move {
            match consume::run(&app.name, &log, &host, &app.consume, None).await {
                Ok(Outcome::Parked { topic, offset }) => {
                    tracing::error!(app = %app.name, topic, offset, "parked; unit degraded (fix the app, ship the hash)");
                }
                Ok(Outcome::Completed { .. }) => {
                    tracing::error!(app = %app.name, "consume loop ended unexpectedly");
                }
                Err(e) => {
                    tracing::error!(app = %app.name, error = %format!("{e:#}"), "consume loop failed");
                }
            }
        }));
    }

    // Loops return only on park or failure; stay resident so the unit is visibly degraded,
    // not gone.
    futures_util::future::join_all(loops).await;
    std::future::pending::<()>().await;
    Ok(())
}
