//! The converge role — the pull half of the deploy plane: consume this
//! host's deploy instructions from the log, switch the system, publish the
//! outcome.

use std::path::Path;

use anyhow::{Context, Result};
use event_log::{Cursor, Log};
use futures_util::{StreamExt, pin_mut};
use palm::converge::protocol::{self, Deploy, Status};
use palm::converge::{activate, nix};
use tracing::{Instrument, info, info_span, warn};

/// Consume `host`'s deploys forever; `host` is this member's roster name and
/// the consumer's durable position.
pub async fn run(log: &Log, host: &str) -> Result<()> {
    info!(host = %host, "consuming deploys");
    let stream = log.consume(host, protocol::DEPLOY, Cursor::Resume)?;
    pin_mut!(stream);
    while let Some(event) = stream.next().await {
        let event = event.context("reading the deploy topic")?;
        if event.is::<Deploy>() {
            // The plane's poison policy: an undecodable instruction propagated out
            // uncommitted restarts the daemon onto the same offset forever. Warn and
            // commit past it — the runtime's park is for apps, not the plane.
            match event.decode::<Deploy>() {
                Ok(deploy) if deploy.host == host => {
                    let span = info_span!("deploy", host = %deploy.host, closure = %deploy.closure);
                    converge_deploy(log, &deploy).instrument(span).await?;
                }
                Ok(_) => {}
                Err(e) => warn!(
                    error = format!("{e:#}"),
                    offset = event.offset,
                    "skipping undecodable deploy"
                ),
            }
        }
        // Commit after the effect: at-least-once, and converging to a closure
        // the host already runs is a no-op.
        log.commit(host, protocol::DEPLOY, event.offset).await?;
    }
    Ok(())
}

async fn converge_deploy(log: &Log, deploy: &Deploy) -> Result<()> {
    let status = converge(deploy);
    if status.ok {
        info!(detail = %status.detail, "converged");
    } else {
        warn!(detail = %status.detail, "converge failed");
    }
    log.publish(protocol::STATUS, &status)
        .await
        .context("publishing status")?;
    Ok(())
}

fn converge(deploy: &Deploy) -> Status {
    let mut status = Status {
        host: deploy.host.clone(),
        closure: deploy.closure.clone(),
        ok: false,
        detail: String::new(),
    };
    match apply(Path::new(&deploy.closure)) {
        Ok(detail) => {
            status.ok = true;
            status.detail = detail;
        }
        Err(e) => status.detail = format!("{e:#}"),
    }
    status
}

fn apply(toplevel: &Path) -> Result<String> {
    if activate::current_generation().as_deref() == Some(toplevel) {
        return Ok("already current".into());
    }
    nix::realise(toplevel)?;
    activate::activate(toplevel)?;
    Ok("switched".into())
}
