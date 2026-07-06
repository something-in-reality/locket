//! The builder role: consume build instructions, build every host of the
//! rev's committed lock, push each closure to the cache, publish a deploy
//! per host. Seedless — the rev's lock is the truth it builds.

use std::path::Path;

use anyhow::{Context, Result};
use event_log::{Cursor, Log};
use futures::{StreamExt, pin_mut};
use palm::protocol::{self, Build, Deploy};
use palm::{effects, lock::Lock, rev};
use tracing::{info, warn};

/// The cache every builder pushes to; standup creates it under this name.
const CACHE: &str = "012";

pub async fn run(log: Log, host: String) -> Result<()> {
    let consumer = format!("{host}-builder");
    let stream = log.consume(&consumer, protocol::BUILD, Cursor::Resume)?;
    pin_mut!(stream);
    info!("consuming builds");
    while let Some(event) = stream.next().await {
        let event = event.context("reading the build topic")?;
        if event.is::<Build>() {
            let build = event.decode::<Build>()?;
            let span = tracing::info_span!("build", rev = %rev::short(&build.rev));
            let _guard = span.enter();
            // A failed build is reported and committed past — the next push
            // publishes a fresh rev; there is nothing to retry into.
            if let Err(e) = enact(&log, &build).await {
                warn!(error = format!("{e:#}"), "build failed");
            }
        }
        log.commit(&consumer, protocol::BUILD, event.offset).await?;
    }
    Ok(())
}

async fn enact(log: &Log, build: &Build) -> Result<()> {
    let (root, lock) = tokio::task::block_in_place(|| -> Result<_> {
        let root = rev::prefetch(&build.url, &build.rev)?;
        let path = root
            .join("clusters")
            .join(&build.cluster)
            .join("cluster.lock");
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        let lock: Lock = serde_json::from_str(&text).context("parsing the committed lock")?;
        Ok((root, lock))
    })?;

    let lock_path = root
        .join("clusters")
        .join(&build.cluster)
        .join("cluster.lock");
    for host in lock.hosts.keys() {
        let toplevel = tokio::task::block_in_place(|| -> Result<_> {
            let toplevel = effects::nix_build(&root, &lock_path, host.as_str(), "toplevel")?;
            push(&toplevel)?;
            Ok(toplevel)
        })?;
        log.publish(
            protocol::DEPLOY,
            &Deploy {
                host: host.as_str().to_string(),
                closure: toplevel.display().to_string(),
                rev: build.rev.clone(),
            },
        )
        .await?;
        info!(host = %host, closure = %toplevel.display(), "built, pushed, published");
    }
    Ok(())
}

/// Push a closure to the cache. The endpoint is the local carry — the bytes
/// ride the mesh through irohd like everything else.
fn push(toplevel: &Path) -> Result<()> {
    let status = std::process::Command::new("attic")
        .args(["push", CACHE])
        .arg(toplevel)
        .status()
        .context("running attic push — the builder host carries the client")?;
    if !status.success() {
        anyhow::bail!("attic push exited with {status}");
    }
    Ok(())
}
