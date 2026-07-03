//! palmd — the pull half of the deploy plane: consume deploy instructions
//! from the log, converge the local system, publish the outcome. `--enroll`
//! is its birth mode, alive only in the installer image. The seed never
//! comes here.

mod enroll;

use std::io::IsTerminal;
use std::path::Path;

use anyhow::{Context, Result, bail};
use event_log::{Cursor, LOCAL, Log};
use futures::{StreamExt, pin_mut};
use palm::effects;
use palm::protocol::{self, Deploy, Status};
use tracing::{Instrument, info, info_span, warn};

#[tokio::main]
async fn main() -> Result<()> {
    // Diagnostics to stderr; the sink stamps arrivals, so no emitter clock.
    let filter = tracing_subscriber::EnvFilter::builder()
        .with_default_directive(tracing::level_filters::LevelFilter::INFO.into())
        .from_env_lossy();
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .without_time()
        .init();

    let mut args = std::env::args().skip(1);
    if let Some(flag) = args.next() {
        if flag != "--enroll" {
            bail!("unknown argument `{flag}` — palmd runs bare, or with --enroll");
        }
        let (mut cluster, mut relay) = (None, None);
        while let Some(flag) = args.next() {
            match flag.as_str() {
                "--cluster" => cluster = args.next(),
                "--relay" => relay = args.next(),
                other => bail!("unknown enroll argument `{other}`"),
            }
        }
        let cluster = cluster.context("--enroll needs --cluster <name>")?;
        return enroll::run(&cluster, relay.as_deref()).await;
    }

    let host = hostname()?;
    let log = Log::open(LOCAL).await?;
    info!(host = %host, "consuming deploys");

    let stream = log.consume(&host, protocol::DEPLOY, Cursor::Resume)?;
    pin_mut!(stream);
    while let Some(event) = stream.next().await {
        let event = event.context("reading the deploy topic")?;
        if event.is::<Deploy>() {
            let deploy = event.decode::<Deploy>()?;
            if deploy.host == host {
                let span = info_span!("deploy", host = %deploy.host, closure = %deploy.closure);
                converge_deploy(&log, &deploy).instrument(span).await?;
            }
        }
        // Commit after the effect: at-least-once, and converging to a closure
        // the host already runs is a no-op.
        log.commit(&host, protocol::DEPLOY, event.offset).await?;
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
