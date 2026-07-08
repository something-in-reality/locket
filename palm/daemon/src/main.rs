//! palm-daemon — the pull half of the deploy plane: consume deploy instructions
//! from the log, converge the local system, publish the outcome. `--enroll`
//! is its enrollment mode, alive only in the installer image. The seed never
//! comes here.

mod build;
mod deliver;
mod enroll;

use std::io::IsTerminal;
use std::path::Path;

use anyhow::{Context, Result, bail};
use event_log::{Cursor, LOCAL, Log};
use futures::{StreamExt, pin_mut};
use palm::converge::protocol::{self, Deploy, Status};
use palm::converge::{activate, nix};
use tracing::{Instrument, info, info_span, warn};

#[tokio::main]
async fn main() -> Result<()> {
    // Diagnostics to stderr; the sink stamps arrivals, so no emitter clock.
    let mut filter = tracing_subscriber::EnvFilter::builder()
        .with_default_directive(tracing::level_filters::LevelFilter::INFO.into())
        .from_env_lossy();
    // The log's tcp client ERRORs `stream_id_not_found` on every poll of a topic
    // no producer has touched yet — upstream of the resilient consume loop, which
    // already reports failures. ERROR is tracing's least verbose level, so the
    // only per-module silencer is `off`; RUST_LOG restores it for debugging.
    if std::env::var_os("RUST_LOG").is_none() {
        filter = filter.add_directive("iggy::tcp::tcp_client=off".parse()?);
    }
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .without_time()
        .init();

    let mut args = std::env::args().skip(1);
    if let Some(flag) = args.next() {
        let carrier = args.next();
        if flag != "--enroll" || args.next().is_some() {
            bail!("palm-daemon runs bare or with --enroll <disk|metadata>");
        }
        // The carrier is the image's word, never probed: the installer ISO
        // says disk, the cloud member image says metadata.
        let carrier: enroll::Carrier = carrier
            .context("--enroll names the image's carrier: disk or metadata")?
            .parse()?;
        return enroll::run(carrier).await;
    }

    let host = hostname()?;
    let log = Log::open(LOCAL).await?;

    // The builder role rides the same daemon — the plane sets the flag on
    // the one host the cluster names.
    if std::env::var_os("PALM_DAEMON_BUILD").is_some() {
        let build_log = Log::open(LOCAL).await?;
        let build_host = host.clone();
        tokio::spawn(async move {
            if let Err(e) = build::run(build_log, build_host).await {
                warn!(error = format!("{e:#}"), "the build loop died");
            }
        });
    }

    tokio::spawn(async {
        if let Err(e) = deliver::serve().await {
            warn!(error = format!("{e:#}"), "the deliver door closed");
        }
    });

    info!(host = %host, "consuming deploys");

    let stream = log.consume(&host, protocol::DEPLOY, Cursor::Resume)?;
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
                    converge_deploy(&log, &deploy).instrument(span).await?;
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
    if activate::current_generation().as_deref() == Some(toplevel) {
        return Ok("already current".into());
    }
    nix::realise(toplevel)?;
    activate::activate(toplevel)?;
    Ok("switched".into())
}
