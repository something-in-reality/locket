//! `locket-runner`: the unit `runner`, running the host's apps in one engine.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use client::Client;
use client::identity::Report;
use runner::{Config, Runner};
use tokio::signal::unix::{SignalKind, signal};

/// Runs a host's apps, WebAssembly components of WASI worlds, over the locket.
#[derive(Parser)]
#[command(name = "locket-runner", version)]
struct Arguments {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Runs the apps of the configuration, as the unit whose credential systemd passes; `SIGHUP`
    /// reads the configuration again.
    Run {
        /// The configuration's file.
        config: PathBuf,
    },
    /// Loads every app of the configuration against its grants, without joining the locket.
    Check {
        /// The configuration's file.
        config: PathBuf,
    },
}

fn main() -> ExitCode {
    // The process's one TLS provider, which wasi-http's sender of an app's requests takes.
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .expect("no provider is installed before `main`'s");
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .without_time()
        .init();
    let arguments = Arguments::parse();
    let ran = match arguments.command {
        Command::Check { config } => Config::read(config).and_then(|config| runner::check(&config)),
        Command::Run { config } => tokio::runtime::Runtime::new()
            .expect("the process starts a runtime")
            .block_on(run(config)),
    };
    match ran {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {}", Report::new(&error));
            ExitCode::FAILURE
        }
    }
}

/// Runs the apps of the configuration at `path` until the unit is removed or the process is
/// asked to stop, reading the configuration again on each `SIGHUP`.
async fn run(path: PathBuf) -> runner::Result<()> {
    let config = Config::read(&path)?;
    let builder = Client::from_systemd().map_err(runner::Error::Connect)?;
    let runner = Runner::connect(builder, config).await?;
    let mut hangup = signal(SignalKind::hangup()).expect("a signal handler");
    let mut terminate = signal(SignalKind::terminate()).expect("a signal handler");
    loop {
        tokio::select! {
            () = runner.client().closed() => return Ok(()),
            _ = terminate.recv() => return Ok(()),
            _ = hangup.recv() => {
                let reloaded = match Config::read(&path) {
                    Ok(config) => runner.reload(config).await,
                    Err(error) => Err(error),
                };
                match reloaded {
                    Ok(()) => tracing::info!("configuration reloaded"),
                    Err(error) => tracing::error!(error = %Report::new(&error), "failed to reload"),
                }
            }
        }
    }
}
