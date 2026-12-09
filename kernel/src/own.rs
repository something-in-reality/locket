//! The native component `kernel`'s own work with the log: each newer declaration published on
//! `locket:declaration` applied,
//! and, on a host, the kernel's status and its components' diagnostics published.

use std::pin::pin;
use std::time::Duration;

use futures::StreamExt as _;
use log::{Event, Log, Offset, Put};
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
/// reads it: the newest, then each as it is published. Reads again after a failure, with
/// backoff, or once the runtime applies another declaration.
pub(crate) async fn read(runtime: runtime::Kernel, log: Log) {
    let Ok(mut declarations) = runtime.declarations() else {
        return;
    };
    let mut failures = 0;
    loop {
        match log.get(&Signed::TOPIC, "").await {
            Ok(newest) => {
                let from = newest.as_ref().map_or_else(Offset::default, |event| {
                    apply(&runtime, event);
                    event.offset.next()
                });
                failures = 0;
                let mut published = pin!(log.follow(&Signed::TOPIC, from));
                while let Some(Ok(event)) = published.next().await {
                    apply(&runtime, &event);
                }
            }
            Err(error) => tracing::debug!("reading the declaration failed: {error}"),
        }
        failures += 1;
        tokio::select! {
            () = tokio::time::sleep(backoff(failures)) => {}
            changed = declarations.changed() => if changed.is_err() {
                return;
            },
        }
    }
}

/// Hands `runtime` the declaration `event` holds, where it is one.
fn apply(runtime: &runtime::Kernel, event: &Event) {
    let signed = event.value.as_deref().map(schema::decode::<Signed>);
    if let Some(Ok(signed)) = signed
        && let Err(error) = runtime.declare(signed)
    {
        tracing::debug!("the declaration published does not apply: {error}");
    }
}

/// Publishes the kernel's status on `locket:status` as `log`'s author: at each change of what it
/// runs, again with backoff while publishing fails, and every [`STATUS`].
pub(crate) async fn publish_status(runtime: runtime::Kernel, log: Log) {
    let mut published = None;
    let mut failures = 0;
    loop {
        let status = runtime.status();
        let mut wait = STATUS;
        if published.as_ref() != Some(&status) {
            let put = Put {
                topic: Status::TOPIC,
                key: status.host.to_string(),
                value: Some(schema::encode(&status)),
                when: None,
            };
            match log.append(vec![put]).await {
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
    while let Some(diagnostic) = lines.recv().await {
        let put = Put {
            topic: Diagnostic::TOPIC,
            key: String::new(),
            value: Some(schema::encode(&diagnostic)),
            when: None,
        };
        if let Err(error) = log.append(vec![put]).await {
            tracing::debug!("publishing a diagnostic failed: {error}");
        }
    }
}
