//! The native component `kernel`: the requests it handles, [`Declare`] and [`Declared`]; and
//! its own work with the log: each newer declaration published on `locket:declaration` applied,
//! and, on a host, the kernel's status, with the addresses its endpoint holds, and its
//! components' diagnostics published.

use std::pin::pin;
use std::sync::{Arc, Weak};
use std::time::Duration;

use futures::StreamExt as _;
use log::{Item, Log, Offset, Record, Table, Topic};
use schema::declaration::{Declaration, Signed};
use schema::kernel::{Declare, Declared, Diagnostic, Status};
use schema::native::Request as _;
use schema::{Error, Event as _, Result};
use tokio::sync::{Notify, mpsc, watch};
use tokio::time::MissedTickBehavior;

use crate::inner::Inner;
use crate::wire::Head;
use crate::{Message, message};

/// How often a host's kernel publishes its status while nothing changes.
const STATUS: Duration = Duration::from_secs(60);

/// The wait after a first failure; it doubles with each failure after.
const FIRST: Duration = Duration::from_secs(1);

/// The longest wait after a failure.
const LONGEST: Duration = Duration::from_secs(60);

/// Returns the wait after the `failures`th failure in a row.
fn backoff(failures: u32) -> Duration {
    crate::instance::backoff(FIRST, LONGEST, failures)
}

/// Answers `message`, the values of `request` to `kernel`: applies the declaration [`Declare`]
/// hands it and answers the IP addresses its endpoint holds, or answers [`Declared`] with the
/// one it keeps.
///
/// # Errors
///
/// Returns [`Error::Reject`] where the request is neither, its values are not its type's, or the
/// declaration does not apply.
pub(crate) fn handle(inner: &Inner, request: &Head, message: Message) -> Result<Message> {
    if request.interface != Declare::INTERFACE {
        return Err(Error::Reject(format!(
            "`kernel` handles no `{}`",
            request.interface
        )));
    }
    match request.function.as_str() {
        Declare::FUNCTION => {
            let Declare { signed } = message::decode::<Declare>(message)?.value;
            inner.declare(signed)?;
            let addresses = inner.endpoint.addresses().iter().map(ToString::to_string);
            message::encode(Message::from(addresses.collect::<Vec<String>>()))
        }
        Declared::FUNCTION => message::encode(Message::from(inner.kept())),
        function => Err(Error::Reject(format!("`kernel` has no `{function}`"))),
    }
}

/// Applies each newer declaration published on `locket:declaration` to `inner`, as `log`, the
/// kernel's, reads it: the newest, then each as it is published. Subscribes again after a
/// failure, after the last declaration read, with backoff, or once the kernel applies another
/// declaration, as `declarations` tells. Returns once the kernel is dropped.
pub(crate) async fn read(
    inner: Weak<Inner>,
    log: Log,
    mut declarations: watch::Receiver<Option<Arc<Declaration>>>,
) {
    let mut from = Offset::default();
    let mut failures = 0;
    loop {
        let mut published = pin!(log.subscribe(&Signed::TOPIC, from));
        let (mut newest, mut live) = (None, false);
        while let Some(item) = published.next().await {
            match item {
                Ok(Item::Record(event)) => {
                    from = event.offset.next();
                    failures = 0;
                    if live {
                        apply(&inner, Some(event));
                    } else {
                        newest = Some(event);
                    }
                }
                Ok(Item::Live) => {
                    live = true;
                    apply(&inner, newest.take());
                }
                Err(error) => {
                    tracing::debug!("reading the declaration failed: {error}");
                    break;
                }
            }
        }
        apply(&inner, newest);
        failures += 1;
        tokio::select! {
            biased;
            () = tokio::time::sleep(backoff(failures)) => {}
            changed = declarations.changed() => if changed.is_err() {
                return;
            },
        }
    }
}

/// Hands `inner` the declaration `event` holds, where it holds one.
fn apply(inner: &Weak<Inner>, event: Option<Record>) {
    let signed = event.and_then(|event| event.value);
    if let Some(Ok(signed)) = signed.as_deref().map(schema::decode::<Signed>)
        && let Some(inner) = inner.upgrade()
        && let Err(error) = inner.declare(signed)
    {
        tracing::debug!("the declaration published does not apply: {error}");
    }
}

/// Publishes the status of `inner` on `locket:status` as `log`'s author wherever the log's
/// newest status of its host is not what it runs: at its start, at each change of what it runs,
/// which `changed` is notified of, at each change of the addresses its endpoint holds, and at
/// each event of its host's the log holds after; again with backoff while publishing fails; and
/// every [`STATUS`]. Returns once the kernel stops or is dropped.
pub(crate) async fn publish_status(inner: Weak<Inner>, changed: Arc<Notify>, log: Log) {
    let Some(mut readdressed) = inner
        .upgrade()
        .map(|inner| inner.endpoint.watch_addresses())
    else {
        return;
    };
    let statuses = log.topic::<Status>();
    let mut published: Option<(Offset, Status)> = None;
    let mut every = tokio::time::interval_at(tokio::time::Instant::now() + STATUS, STATUS);
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let (mut due, mut failures) = (true, 0);
    while let Some(mut logged) = follow(&statuses, &inner).await {
        loop {
            let Some(status) = running(&inner) else {
                return;
            };
            let held = holds(&logged.borrow_and_update(), published.as_ref(), &status);
            let mut retry = None;
            if due || !held {
                match statuses.set(&status).await {
                    Ok(offset) => {
                        published = Some((offset, status));
                        (due, failures) = (false, 0);
                    }
                    Err(error) => {
                        tracing::debug!("publishing the status failed: {error}");
                        failures += 1;
                        retry = Some(backoff(failures));
                    }
                }
            }
            let retried = async {
                match retry {
                    Some(wait) => tokio::time::sleep(wait).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                () = changed.notified() => {}
                Some(_) = readdressed.next() => {}
                folded = logged.changed() => if folded.is_err() {
                    break;
                },
                _ = every.tick() => due = true,
                () = retried => {}
            }
        }
    }
}

/// Returns the status of the kernel `inner`, while it runs.
fn running(inner: &Weak<Inner>) -> Option<Status> {
    let inner = inner.upgrade().filter(|inner| !inner.is_stopped())?;
    Some(inner.status())
}

/// Returns the table of `locket:status` as `statuses` reads it, once the log answers, reading
/// it again with backoff while it does not; `None` once the kernel `inner` stops or is dropped.
async fn follow(
    statuses: &Topic<Status>,
    inner: &Weak<Inner>,
) -> Option<watch::Receiver<Table<Status>>> {
    let mut failures = 0;
    while running(inner).is_some() {
        match statuses.table().await {
            Ok(table) => return Some(table),
            Err(error) => {
                tracing::debug!("reading the statuses failed: {error}");
                failures += 1;
                tokio::time::sleep(backoff(failures)).await;
            }
        }
    }
    None
}

/// Returns whether the newest status of `status`'s host the log holds is `status`: the newer of
/// its event `logged` folds and the one `published` appended, with its offset.
fn holds(logged: &Table<Status>, published: Option<&(Offset, Status)>, status: &Status) -> bool {
    let folded = logged
        .get(status.host.as_str())
        .and_then(|event| Some((event.offset, event.value.as_ref()?)));
    let appended = published.map(|(offset, status)| (*offset, status));
    let newest = folded
        .into_iter()
        .chain(appended)
        .max_by_key(|(offset, _)| *offset);
    newest.is_some_and(|(_, newest)| newest == status)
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
