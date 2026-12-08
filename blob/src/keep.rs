//! What a store host keeps: the blobs the newest objects of every container the declaration
//! grants name, each pulled as its event arrives from the host of the event's author.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::convert::Infallible;
use std::time::Duration;

use kernel::Kernel;
use locket::blob::Object;
use locket::declaration::Declaration;
use locket::{Error, Hash, Result, native};
use log::{Event, Log, Offset, Topic};
use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::Shared;
use crate::objects::{PAGE, held, providers};

/// The wait after a follower's pass first fails.
const FIRST: Duration = Duration::from_secs(1);

/// The longest wait after a follower's pass fails.
const LAST: Duration = Duration::from_mins(1);

/// Returns the containers `host` follows under `declaration`: every one granted where it is a
/// store host, and none elsewhere.
pub(crate) fn followed(declaration: &Declaration, host: &str) -> BTreeSet<String> {
    if !declaration.stores().contains(&host) {
        return BTreeSet::new();
    }
    declaration
        .containers()
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// Returns the blobs this host keeps beside the tags of its store: on a store host, those the
/// newest objects of every container the declaration grants name; elsewhere, none.
///
/// # Errors
///
/// Returns [`Error::Retry`] where the kernel holds no declaration or the log does not answer,
/// and [`Error::Reject`] where the log refuses `blob` a container or a container is no topic.
pub(crate) async fn kept(shared: &Shared) -> Result<HashSet<Hash>> {
    let declaration = shared.kernel().declaration();
    let declaration = declaration.ok_or_else(|| Error::Retry("no declaration".into()))?;
    let mut kept = HashSet::new();
    for container in followed(&declaration, &shared.host) {
        let topic: Topic = container
            .parse()
            .map_err(|error: log::Error| failure(&error))?;
        let events = history(&shared.log, &topic).await?;
        kept.extend(bound(events).into_values().map(|object| object.hash));
    }
    Ok(kept)
}

/// Follows each container `followed` holds, from the start of its topic, and pulls each blob an
/// event names that the store lacks; starts again as `followed` changes, and ends once its
/// sender is dropped.
pub(crate) async fn follow(
    log: Log,
    kernel: Kernel,
    mut followed: watch::Receiver<BTreeSet<String>>,
) {
    loop {
        let containers = followed.borrow_and_update().clone();
        let mut followers = JoinSet::new();
        for topic in containers
            .iter()
            .filter_map(|container| container.parse().ok())
        {
            followers.spawn(pull(log.clone(), kernel.clone(), topic));
        }
        if followed.changed().await.is_err() {
            return;
        }
    }
}

/// Follows `topic` in passes, each from its first event: a pass that fails is followed by
/// another after a wait that doubles from [`FIRST`] to [`LAST`], and the wait begins again at
/// [`FIRST`] once a pass has pulled every event the topic held when it began.
async fn pull(log: Log, kernel: Kernel, topic: Topic) {
    let mut backoff = Backoff::default();
    loop {
        let Err(error) = pass(&log, &kernel, &topic, &mut backoff).await;
        tracing::debug!(%topic, "following a container failed: {error}");
        tokio::time::sleep(backoff.next()).await;
    }
}

/// Pulls the blob of each event of `topic` from its first: those it holds, then each as it
/// arrives. Resets `backoff` once it has pulled those it held.
///
/// # Errors
///
/// Returns the first error of the log or of a pull.
async fn pass(
    log: &Log,
    kernel: &Kernel,
    topic: &Topic,
    backoff: &mut Backoff,
) -> Result<Infallible> {
    let mut from = Offset::default();
    for event in history(log, topic).await? {
        hold(kernel, &event).await?;
        from = event.offset.next();
    }
    backoff.reset();
    loop {
        let event = log
            .next(native::BLOB, topic, from)
            .await
            .map_err(|error| failure(&error))?;
        hold(kernel, &event).await?;
        from = event.offset.next();
    }
}

/// The wait before a follower's next pass: doubling from [`FIRST`] to [`LAST`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Backoff(Duration);

impl Default for Backoff {
    fn default() -> Backoff {
        Backoff(FIRST)
    }
}

impl Backoff {
    /// Returns the wait, and doubles the next one up to [`LAST`].
    fn next(&mut self) -> Duration {
        let wait = self.0;
        self.0 = (wait * 2).min(LAST);
        wait
    }

    /// Begins the waits again at [`FIRST`].
    fn reset(&mut self) {
        *self = Backoff::default();
    }
}

/// Brings the blob `event` names into the store, pulled from the host of its author and then the
/// store hosts, where the store lacks it. An event that removes its object, or whose value is no
/// object, names no blob.
async fn hold(kernel: &Kernel, event: &Event) -> Result<()> {
    let Some(Ok(object)) = event.value.as_deref().map(locket::decode::<Object>) else {
        return Ok(());
    };
    let store = kernel.store()?;
    if held(&store, object.hash).await {
        return Ok(());
    }
    let declaration = kernel.declaration();
    let declaration = declaration.ok_or_else(|| Error::Retry("no declaration".into()))?;
    let providers = providers(&declaration, Some(&event.host));
    store.fetch(object.hash, &providers).await
}

/// Returns every event `topic` keeps, read as `blob`.
async fn history(log: &Log, topic: &Topic) -> Result<Vec<Event>> {
    let mut events: Vec<Event> = Vec::new();
    loop {
        let from = events
            .last()
            .map_or_else(Offset::default, |event| event.offset.next());
        let page = log.range(native::BLOB, topic, from, PAGE).await;
        let page = page.map_err(|error| failure(&error))?;
        let done = page.len() < PAGE;
        events.extend(page);
        if done {
            return Ok(events);
        }
    }
}

/// Returns the object each name of a container is bound to, from its events in order: a name's
/// newest event binds it, and a removal, or a value that is no object, unbinds it.
fn bound(events: impl IntoIterator<Item = Event>) -> BTreeMap<String, Object> {
    let mut bound = BTreeMap::new();
    for event in events {
        let Some(name) = event.key else {
            continue;
        };
        let object = event.value.as_deref().map(locket::decode::<Object>);
        match object {
            Some(Ok(object)) => bound.insert(name, object),
            Some(Err(_)) | None => bound.remove(&name),
        };
    }
    bound
}

/// Returns `error` as the contract's: a transient one may be retried.
fn failure(error: &log::Error) -> Error {
    if error.is_transient() {
        Error::Retry(error.to_string())
    } else {
        Error::Reject(error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(offset: u64, key: Option<&str>, value: Option<Vec<u8>>, host: &str) -> Event {
        Event {
            topic: "app:files@1".parse().expect("a topic"),
            offset: offset.into(),
            key: key.map(str::to_owned),
            value,
            host: host.to_owned(),
            author: "app".to_owned(),
            time: 0,
        }
    }

    fn object(byte: u8) -> Object {
        Object {
            hash: Hash([byte; 32]),
            size: u64::from(byte),
        }
    }

    // A name is bound by its newest event, and unbound by a removal or a value that is no object;
    // an event of no key binds nothing.
    #[test]
    fn a_name_is_bound_by_its_newest_event() {
        let encoded = |byte| Some(locket::encode(&object(byte)));
        let events = [
            event(0, Some("a"), encoded(1), "one"),
            event(1, Some("b"), encoded(2), "one"),
            event(2, Some("a"), encoded(3), "two"),
            event(3, Some("b"), None, "one"),
            event(4, Some("c"), encoded(4), "one"),
            event(5, Some("c"), Some(b"no object".to_vec()), "one"),
            event(6, None, encoded(5), "one"),
        ];
        let expected = BTreeMap::from([("a".to_owned(), object(3))]);
        assert_eq!(bound(events), expected);
    }

    // The wait after a failed pass doubles from the first to the last, and begins again once a
    // pass succeeds.
    #[test]
    fn the_wait_after_a_failed_pass_doubles_to_a_minute_and_resets() {
        let mut backoff = Backoff::default();
        let waits: Vec<u64> = (0..8).map(|_| backoff.next().as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60]);
        backoff.reset();
        assert_eq!(backoff.next(), FIRST);
    }
}
