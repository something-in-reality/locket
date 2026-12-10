//! The native component `kernel`'s own work with the log: each newer declaration published on
//! `locket:declaration` applied,
//! and, on a host, the kernel's status and its components' diagnostics published.

use std::pin::pin;
use std::time::Duration;

use futures::StreamExt as _;
use log::{Event, Item, Log, Offset};
use schema::Event as _;
use schema::declaration::Signed;
use schema::kernel::{Diagnostic, Status};
use tokio::sync::mpsc;

/// How often a host's kernel publishes its status while nothing changes.
const STATUS: Duration = Duration::from_secs(60);

/// The wait after a first failure; it doubles with each failure after.
const FIRST: Duration = Duration::from_secs(1);

/// The longest wait after a failure.
const LONGEST: Duration = Duration::from_secs(60);

/// Returns the wait after the `failures`th failure in a row.
fn backoff(failures: u32) -> Duration {
    schema::backoff(FIRST, LONGEST, failures)
}

/// Applies each newer declaration published on `locket:declaration`, as `log`, the kernel's,
/// reads it: the newest, then each as it is published. Subscribes again after a failure, after
/// the last declaration read, with backoff, or once the runtime applies another declaration.
pub(crate) async fn read(runtime: runtime::Kernel, log: Log) {
    let Ok(mut declarations) = runtime.declarations() else {
        return;
    };
    let mut from = Offset::default();
    let mut failures = 0;
    loop {
        let mut published = pin!(log.subscribe(&Signed::TOPIC, from));
        let (mut newest, mut live) = (None, false);
        while let Some(item) = published.next().await {
            match item {
                Ok(Item::Event(event)) => {
                    from = event.offset.next();
                    failures = 0;
                    if live {
                        apply(&runtime, Some(event));
                    } else {
                        newest = Some(event);
                    }
                }
                Ok(Item::Live) => {
                    live = true;
                    apply(&runtime, newest.take());
                }
                Err(error) => {
                    tracing::debug!("reading the declaration failed: {error}");
                    break;
                }
            }
        }
        apply(&runtime, newest);
        failures += 1;
        tokio::select! {
            () = tokio::time::sleep(backoff(failures)) => {}
            changed = declarations.changed() => if changed.is_err() {
                return;
            },
        }
    }
}

/// Hands `runtime` the declaration `event` holds, where it holds one.
fn apply(runtime: &runtime::Kernel, event: Option<Event>) {
    let signed = event.and_then(|event| event.value);
    if let Some(Ok(signed)) = signed.as_deref().map(schema::decode::<Signed>)
        && let Err(error) = runtime.declare(signed)
    {
        tracing::debug!("the declaration published does not apply: {error}");
    }
}

/// Publishes the kernel's status on `locket:status` as `log`'s author: at each change of what it
/// runs, again with backoff while publishing fails, and every [`STATUS`].
pub(crate) async fn publish_status(runtime: runtime::Kernel, log: Log) {
    let statuses = log.topic::<Status>();
    let mut published = None;
    let mut failures = 0;
    loop {
        let status = runtime.status();
        let mut wait = STATUS;
        if published.as_ref() != Some(&status) {
            match statuses.set(&status).await {
                Ok(_) => {
                    published = Some(status);
                    failures = 0;
                }
                Err(error) => {
                    tracing::debug!("publishing the status failed: {error}");
                    failures += 1;
                    wait = backoff(failures);
                }
            }
        }
        tokio::select! {
            changed = runtime.changed() => if changed.is_err() {
                return;
            },
            () = tokio::time::sleep(wait) => published = None,
        }
    }
}

/// Publishes each diagnostic `lines` carries on `locket:diagnostic` as `log`'s author.
pub(crate) async fn publish_diagnostics(mut lines: mpsc::UnboundedReceiver<Diagnostic>, log: Log) {
    let diagnostics = log.topic::<Diagnostic>();
    while let Some(diagnostic) = lines.recv().await {
        if let Err(error) = diagnostics.publish(&diagnostic).await {
            tracing::debug!("publishing a diagnostic failed: {error}");
        }
    }
}
