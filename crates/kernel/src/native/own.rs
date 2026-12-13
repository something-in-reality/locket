//! The native component `kernel`: the requests it handles, [`Declare`] and [`Declared`]; and
//! its own work with the log: each newer declaration published on `locket:declaration` applied,
//! and, on a host, the kernel's status, with the addresses its endpoint holds, and its
//! components' diagnostics published.

use std::sync::{Arc, Weak};
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBuilder};
use futures::StreamExt as _;
use log::{Log, Offset, Record, Start};
use schema::Name;
use schema::declaration::{Declaration, Signed};
use schema::kernel::{Declare, Declared, Diagnostic, Status};
use schema::log::{Followed, Item, Table, Topic};
use schema::native::Request as _;
use schema::{Error, Result};
use tokio::sync::{Notify, mpsc, watch};
use tokio::time::MissedTickBehavior;

use crate::inner::Inner;
use crate::wire::Head;
use crate::{Message, message};

/// How often a host's kernel publishes its status while nothing changes.
const STATUS: Duration = Duration::from_secs(60);

/// The waits after each failure in a row: from a second, doubled, up to a minute, without end.
const WAITS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(Duration::from_secs(60))
    .without_max_times();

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
            "`kernel` does not handle `{}`",
            request.interface
        )));
    }
    match request.function.as_str() {
        Declare::FUNCTION => {
            let Declare { signed } = message::decode::<Declare>(message)?.value;
            inner.declare(signed)?;
            let addresses = inner.endpoint.addresses().into_iter();
            let addresses: Vec<String> = addresses.map(|address| address.to_string()).collect();
            message::encode(Message::from(addresses))
        }
        Declared::FUNCTION => message::encode(Message::from(inner.kept())),
        function => Err(Error::Reject(format!(
            "`kernel` has no function `{function}`"
        ))),
    }
}

/// Applies each newer declaration published on `locket:declaration` to `inner`, as `log`, the
/// kernel's, reads it: the newest, then each as it is published. Subscribes again where the log
/// refuses the reading, with backoff, or once the kernel applies another declaration, as
/// `declarations` tells. Returns once the kernel is dropped.
pub(crate) async fn read(
    inner: Weak<Inner>,
    log: Log,
    mut declarations: watch::Receiver<Option<Arc<Declaration>>>,
) {
    let published = log.topic::<Signed>();
    let mut waits = WAITS.build();
    loop {
        let subscribed = tokio::select! {
            biased;
            changed = declarations.changed() => match changed {
                Ok(()) => continue,
                Err(_) => return,
            },
            subscribed = published.subscribe(Start::Newest) => subscribed,
        };
        let mut newest = match subscribed {
            Ok(newest) => Some(newest),
            Err(error) => {
                tracing::debug!("failed to read the declaration: {error}");
                None
            }
        };
        while let Some(newest) = &mut newest {
            let item = tokio::select! {
                biased;
                changed = declarations.changed() => match changed {
                    Ok(()) => continue,
                    Err(_) => return,
                },
                item = newest.next() => item,
            };
            match item {
                Some(Ok(Item::Event(event))) => {
                    waits = WAITS.build();
                    apply(&inner, event);
                }
                Some(Ok(Item::Bookmark(_))) => {}
                Some(Err(error)) => tracing::debug!("failed to read the declaration: {error}"),
                None => break,
            }
        }
        let wait = waits.next().expect("the waits are without end");
        tokio::select! {
            biased;
            () = tokio::time::sleep(wait) => {}
            changed = declarations.changed() => if changed.is_err() {
                return;
            },
        }
    }
}

/// Hands `inner` the declaration `event` holds, where it holds one.
fn apply(inner: &Weak<Inner>, event: Record) {
    let signed = event.value;
    if let Some(Ok(signed)) = signed.as_deref().map(schema::decode::<Signed>)
        && let Some(inner) = inner.upgrade()
        && let Err(error) = inner.declare(signed)
    {
        tracing::debug!("failed to apply the published declaration: {error}");
    }
}

/// Publishes the status of `inner` on `locket:status` as `log`'s author wherever the log's
/// newest status of its host is not what it runs: at its start, at each change of what it runs,
/// which `changed` is notified of, at each change of the addresses its endpoint holds or of the
/// state of `log`'s store, and at
/// each event of its host's the log holds after, which it reads as a subscription to its host's
/// key; again with backoff while publishing fails; and every [`STATUS`]. Returns once the kernel
/// stops or is dropped.
pub(crate) async fn publish_status(inner: Weak<Inner>, changed: Arc<Notify>, log: Log) {
    let Some((mut readdressed, mut store)) = inner.upgrade().map(|inner| {
        let readdressed = inner.endpoint.watch_addresses();
        (readdressed, inner.natives.log.state())
    }) else {
        return;
    };
    let Some(host) = running(&inner).map(|status| status.host) else {
        return;
    };
    let statuses = log.topic::<Status>();
    let mut logged: Option<Followed<Status, Log>> = None;
    let mut published: Option<(Offset, Status)> = None;
    let mut every = tokio::time::interval_at(tokio::time::Instant::now() + STATUS, STATUS);
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut due = true;
    let mut waits = WAITS.build();
    loop {
        let Some(status) = running(&inner) else {
            return;
        };
        let mut retry = None;
        let table = logged.as_ref().map(Followed::table);
        if due || !holds(table, published.as_ref(), &status) {
            match statuses.set(&status).await {
                Ok(offset) => {
                    published = Some((offset, status));
                    due = false;
                    waits = WAITS.build();
                }
                Err(error) => {
                    tracing::debug!("failed to publish status: {error}");
                    retry = Some(waits.next().expect("the waits are without end"));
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
            Ok(()) = store.changed() => {}
            folded = follow(&statuses, &host, &mut logged) => if let Err(error) = folded {
                tracing::debug!("failed to read status: {error}");
                let wait = waits.next().expect("the waits are without end");
                tokio::time::sleep(wait).await;
                logged = None;
            },
            _ = every.tick() => due = true,
            () = retried => {}
        }
    }
}

/// Returns the status of the kernel `inner`, while it runs.
fn running(inner: &Weak<Inner>) -> Option<Status> {
    let inner = inner.upgrade().filter(|inner| !inner.is_stopped())?;
    Some(inner.status())
}

/// Folds `host`'s statuses on `statuses` into `logged` to the next bookmark: from the topic as
/// it stands where `logged` holds none. Cancel safe: a subscription dropped before it is folded
/// is made again.
async fn follow(
    statuses: &Topic<Status, Log>,
    host: &Name,
    logged: &mut Option<Followed<Status, Log>>,
) -> log::Result<()> {
    match logged {
        Some(logged) => logged.changed().await,
        None => {
            *logged = Some(statuses.follow_key(host).await?);
            Ok(())
        }
    }
}

/// Returns whether the newest status of `status`'s host the log holds is `status`: the newer of
/// its event `logged` folds and the one `published` appended, with its offset.
fn holds(
    logged: Option<&Table<Status>>,
    published: Option<&(Offset, Status)>,
    status: &Status,
) -> bool {
    let folded = (logged.and_then(|logged| logged.get(status.host.as_str())))
        .and_then(|event| Some((event.offset, event.value.as_ref()?)));
    let appended = published.map(|(offset, status)| (*offset, status));
    let newest = folded
        .into_iter()
        .chain(appended)
        .max_by_key(|(offset, _)| *offset);
    newest.is_some_and(|(_, newest)| newest == status)
}

/// Publishes each diagnostic `lines` carries on `locket:diagnostic` as `log`'s author.
pub(crate) async fn publish_diagnostics(mut lines: mpsc::Receiver<Diagnostic>, log: Log) {
    let diagnostics = log.topic::<Diagnostic>();
    while let Some(diagnostic) = lines.recv().await {
        if let Err(error) = diagnostics.publish(&diagnostic).await {
            tracing::debug!("failed to publish a diagnostic: {error}");
        }
    }
}
