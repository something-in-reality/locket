//! The builder role: consume build instructions, build every host of the
//! rev's committed lock, publish a deploy per host. Seedless — the rev's
//! lock is the truth it builds.

use std::path::Path;

use anyhow::{Context, Result};
use event_log::{Cursor, Log};
use futures_util::{StreamExt, pin_mut};
use palm::HostName;
use palm::converge::protocol::{self, Build, Deploy};
use palm::converge::{self, nix};
use palm::lock::Lock;
use palm::repo::remote;
use tracing::{info, warn};

use crate::store::{Store, ingest};

pub async fn run(log: Log, host: String, store: Store) -> Result<()> {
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
            // A superseded instruction is dead work: only the newest rev is
            // the fleet's target, so anything older commits past unbuilt.
            if superseded(&log, event.offset).await? {
                info!("superseded — skipped");
            } else if let Err(e) = enact(&log, &store, &build, &host).await {
                // A failed build is reported and committed past — the next
                // push publishes a fresh rev; there is nothing to retry into.
                warn!(error = format!("{e:#}"), "build failed");
            }
        }
        log.commit(&consumer, protocol::BUILD, event.offset).await?;
    }
    Ok(())
}

/// Whether a newer build instruction already stands past `offset`.
async fn superseded(log: &Log, offset: u64) -> Result<bool> {
    let events = log.replay(protocol::BUILD).await?;
    Ok(events.iter().any(|e| e.offset > offset && e.is::<Build>()))
}

async fn enact(log: &Log, store: &Store, build: &Build, host: &str) -> Result<()> {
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

    // The rev's own lock names its builder; a member the rev does not name
    // walks away — the role is the fact's, never the running config's.
    if lock.builder_host().map(HostName::as_str) != Some(host) {
        info!("this rev names another builder — skipped");
        return Ok(());
    }

    let lock_path = root
        .join("clusters")
        .join(&build.cluster)
        .join("cluster.lock");
    // The plane's failure policy (converge::converged): each host is caught and
    // reported, the rest keep converging, the pass fails naming the casualties.
    let mut failed = Vec::new();
    for host in lock.hosts.keys() {
        if let Err(e) = enact_host(log, store, &root, &lock_path, &lock, host, &build.rev).await {
            warn!(host = %host, error = format!("{e:#}"), "failed");
            failed.push(host.to_string());
        }
    }
    converge::converged(&failed)
}

/// The builder's signing credential, delivered by palm every push.
const SIGNING_KEY: &str = "/var/lib/secrets/nix-signing.key";

/// One host's build-and-publish: build the closure, sign it, ingest it into
/// the blob store, publish its facts, then its deploy instruction — a member
/// substituting through the face finds every fact already on the log.
async fn enact_host(
    log: &Log,
    store: &Store,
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
    let (facts, fresh) = ingest::closure(store, &toplevel).await?;
    for fact in &facts {
        log.publish(protocol::CLOSURE, fact).await?;
    }
    // The facts are on the log: a sweep's replay now sees them and grace
    // runs from their timestamps — the temp tags' in-flight duty is done.
    drop(fresh);
    if !facts.is_empty() {
        info!(host = %host, paths = facts.len(), "closure ingested, facts published");
    }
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
