//! palmd — the pull half of the deploy plane: consume deploy instructions
//! from the log, converge the local system, publish the outcome. The seed
//! never comes here.

use std::path::Path;

use anyhow::{Context, Result};
use event_log::{Cursor, LOCAL, Log};
use futures::{StreamExt, pin_mut};
use palm::effects;
use palm::protocol::{self, Deploy, Status};

#[tokio::main]
async fn main() -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let host = hostname()?;
    let log = Log::open(LOCAL).await?;
    tracing::info!(host, "consuming deploy instructions");

    let stream = log.consume(&host, protocol::DEPLOY, Cursor::Resume)?;
    pin_mut!(stream);
    while let Some(event) = stream.next().await {
        let event = event.context("reading the deploy topic")?;
        if event.is::<Deploy>() {
            let deploy = event.decode::<Deploy>()?;
            if deploy.host == host {
                let status = converge(&deploy);
                tracing::info!(
                    closure = deploy.closure,
                    ok = status.ok,
                    "{}",
                    status.detail
                );
                log.publish(protocol::STATUS, &status).await?;
            }
        }
        // Commit after the effect: at-least-once, and converging to a closure
        // the host already runs is a no-op.
        log.commit(&host, protocol::DEPLOY, event.offset).await?;
    }
    Ok(())
}

fn hostname() -> Result<String> {
    Ok(std::fs::read_to_string("/proc/sys/kernel/hostname")
        .context("reading hostname")?
        .trim()
        .to_string())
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
    if effects::current_generation().as_deref() == Some(toplevel) {
        return Ok("already current".into());
    }
    effects::realise(toplevel)?;
    effects::activate(toplevel)?;
    Ok("switched".into())
}
