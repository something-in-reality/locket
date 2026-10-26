//! belmont-log: the cluster's log service. It reads its access table from `--config`, keeps its
//! store in `$STATE_DIRECTORY`, binds its endpoint under the key systemd hands it as the credential
//! `endpoint-key`, logs to the journal, and serves the log until systemd stops it. When the store
//! stops writing, it exits with an error, and systemd restarts it from the store's journal.

use std::env;
use std::path::PathBuf;

use anyhow::{Context as _, Result, anyhow};
use clap::Parser;
use identity::{Format, SecretKey};
use iroh::Endpoint;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use log::Access;
use log::server::Server;
use tokio::signal::unix::{SignalKind, signal};
use tracing::info;
use tracing_subscriber::prelude::*;
use zeroize::Zeroizing;

/// The credential that holds the service's endpoint key, in its `Format`.
const ENDPOINT_KEY: &str = "endpoint-key";

/// The command line.
#[derive(Debug, Parser)]
#[command(version, about = "Serves the cluster's log")]
struct Arguments {
    /// The access table, as TOML: the members, the cluster endpoint, and each topic with its
    /// writers.
    #[arg(long)]
    config: PathBuf,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::registry()
        .with(tracing_journald::layer().context("connecting to the journal")?)
        .init();
    let arguments = Arguments::parse();
    let text = fs_err::read_to_string(&arguments.config)?;
    let access: Access = toml::from_str(&text).with_context(|| {
        format!(
            "reading {} as the log's access table",
            arguments.config.display()
        )
    })?;
    let key = Zeroizing::new(fs_err::read(
        directory("CREDENTIALS_DIRECTORY")?.join(ENDPOINT_KEY),
    )?);
    let key = SecretKey::decode(&key).context("reading the endpoint key")?;
    let server = Server::open(directory("STATE_DIRECTORY")?, access)?;
    let endpoint = Endpoint::builder(presets::N0)
        .secret_key(key)
        .bind()
        .await
        .context("binding the endpoint")?;
    let router = Router::builder(endpoint)
        .accept(log::ALPN, server.clone())
        .spawn();
    info!(id = %router.endpoint().id(), "serving the log");
    let mut terminate = signal(SignalKind::terminate()).context("handling SIGTERM")?;
    let result = tokio::select! {
        _ = terminate.recv() => Ok(()),
        () = server.closed() => Err(anyhow!("the store stopped writing after a failed commit")),
    };
    router.shutdown().await.context("stopping the router")?;
    result
}

/// Returns the directory systemd names in `variable` for the unit.
fn directory(variable: &str) -> Result<PathBuf> {
    env::var_os(variable).map(PathBuf::from).with_context(|| {
        format!("expected ${variable}, which systemd sets for the unit, found none")
    })
}
