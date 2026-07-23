//! The builder role: consume build instructions, build every host of the
//! rev's committed lock, publish a deploy per host. Seedless — the rev's
//! lock is the truth it builds.

use std::path::Path;

use anyhow::{Context, Result};
use event_log::{Cursor, Log};
use futures_util::{StreamExt, pin_mut};
use palm::HostName;
use palm::converge::protocol::{self, Build, Deploy};
use palm::converge::{deploy, nix};
use palm::lock::Lock;
use palm::repo::remote;
use tracing::{info, warn};

pub async fn run(log: Log, host: String) -> Result<()> {
    let consumer = format!("{host}-builder");
    let stream = log.consume(&consumer, protocol::BUILD, Cursor::Resume)?;
    pin_mut!(stream);
    info!("consuming builds");
    while let Some(event) = stream.next().await {
        let event = event.context("reading the build topic")?;
        if event.is::<Build>() {
            let build = event.decode::<Build>()?;
            let span = tracing::info_span!("build", rev = %remote::short(&build.rev));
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
        let root = remote::prefetch(&build.url, &build.rev)?;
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
    // The plane's failure policy (deploy::converged): each host is caught and
    // reported, the rest keep converging, the pass fails naming the casualties.
    let mut failed = Vec::new();
    for host in lock.hosts.keys() {
        if let Err(e) = enact_host(log, &root, &lock_path, &lock, host, &build.rev).await {
            warn!(host = %host, error = format!("{e:#}"), "failed");
            failed.push(host.to_string());
        }
    }
    deploy::converged(&failed)
}

/// The builder's signing credential, delivered by palm every deploy.
const SIGNING_KEY: &str = "/var/lib/secrets/nix-signing.key";

/// One host's build-and-publish: build the closure, sign it, publish its
/// deploy instruction. The closure travels once the object store serves it;
/// until then only the builder's own host can realize it.
async fn enact_host(
    log: &Log,
    root: &Path,
    lock_path: &Path,
    lock: &Lock,
    host: &HostName,
    rev: &str,
) -> Result<()> {
    let toplevel = tokio::task::block_in_place(|| -> Result<_> {
        let toplevel = nix::build(
            root,
            lock_path,
            host.as_str(),
            "toplevel",
            lock.jobs(),
            lock.cores(),
        )?;
        nix::sign(&toplevel, Path::new(SIGNING_KEY))?;
        Ok(toplevel)
    })?;
    log.publish(
        protocol::DEPLOY,
        &Deploy {
            host: host.as_str().to_string(),
            closure: toplevel.display().to_string(),
            rev: rev.to_string(),
        },
    )
    .await?;
    info!(host = %host, closure = %toplevel.display(), "built, published");
    Ok(())
}
