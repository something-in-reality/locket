//! `locket kernel`: a host's kernel, in the foreground until `SIGINT` or `SIGTERM`.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use identity::{Credential, Host};
use kernel::wire::Iroh;
use kernel::{Directories, Kernel};
use tokio::signal::unix::{SignalKind, signal};

/// Runs the kernel of the host whose credential is the file `credential`, its components' state
/// under `state` and its cache under `cache`, until a signal ends it.
pub(crate) async fn run(credential: &Path, state: PathBuf, cache: PathBuf) -> Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_writer(std::io::stderr)
        .init();
    let credential = Credential::<Host>::read(credential)
        .with_context(|| format!("failed to read the credential `{}`", credential.display()))?;
    let wire = Iroh::bind(credential.seed().endpoint_key())
        .await
        .context("failed to bind the endpoint")?;
    let directories = Directories {
        root: "/".into(),
        state,
        cache,
    };
    let kernel = Kernel::host(credential, wire, directories).start();
    let mut terminate = signal(SignalKind::terminate()).context("failed to watch for SIGTERM")?;
    tokio::select! {
        interrupted = tokio::signal::ctrl_c() => interrupted.context("failed to watch for SIGINT")?,
        _ = terminate.recv() => {}
    }
    drop(kernel);
    Ok(())
}
