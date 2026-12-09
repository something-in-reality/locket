//! What a store host keeps: the blobs the newest objects of every container the declaration
//! grants name, each pulled as its event arrives from the host of the event's author, and the
//! components of the newest declaration.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::convert::Infallible;
use std::sync::Weak;
use std::time::Duration;

use schema::blob::Object;
use schema::declaration::Declaration;
use schema::log::{Event, Offset};
use schema::{Hash, Report, Topic};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use crate::objects::PAGE;
use crate::store::Protect;
use crate::{Error, Shared};

/// The wait after a follower's pass first fails.
const FIRST: Duration = Duration::from_secs(1);

/// The longest wait after a follower's pass fails.
const LAST: Duration = Duration::from_mins(1);

/// Returns the containers `host` follows under `declaration`: every one granted where it is a
/// store host, and none elsewhere.
pub(crate) fn followed(declaration: &Declaration, host: &str) -> BTreeSet<Topic> {
    if !declaration.stores().contains(&host) {
        return BTreeSet::new();
    }
    declaration.containers().into_iter().cloned().collect()
}

/// Returns the blobs this host keeps beside the tags of its store: none on a host that is no
/// store host; on a store host, those the newest objects of every container the declaration
/// grants name, and the newest declaration's components.
///
/// # Errors
///
/// Returns [`Error::Undeclared`] where the kernel holds no declaration, and the log's error
/// where it does not answer or refuses `blob` a container.
async fn kept(shared: &Shared) -> Result<HashSet<Hash>, Error> {
    let declaration = shared.declaration().ok_or(Error::Undeclared)?;
    let Some(host) = shared
        .host
        .as_ref()
        .filter(|host| declaration.stores().contains(&host.as_str()))
    else {
        return Ok(HashSet::new());
    };
    let mut kept: HashSet<Hash> = declaration
        .blobs()
        .into_iter()
        .map(|object| object.hash)
        .collect();
    for topic in followed(&declaration, host) {
        let events = history(shared, &topic).await?;
        kept.extend(bound(events).into_values().map(|object| object.hash));
    }
    Ok(kept)
}

/// Answers each question the store's collector asks before a sweep: removes the holds whose time
/// has passed, and protects what this host keeps; skips the sweep where either fails. Ends once
/// the component is dropped.
pub(crate) async fn protect(shared: Weak<Shared>, mut asked: mpsc::Receiver<Protect>) {
    while let Some(answer) = asked.recv().await {
        let Some(shared) = shared.upgrade() else {
            return;
        };
        let protected = async {
            shared.store.expire().await?;
            kept(&shared).await
        };
        let protected = protected.await;
        if let Err(error) = &protected {
            tracing::debug!("the collector skips its sweep: {}", Report::new(&error));
        }
        drop(answer.send(protected.ok()));
    }
}

/// Follows each container `followed` holds, from the start of its topic, and pulls each blob an
/// event names that the store lacks; starts again as `followed` changes, and ends once its
/// sender is dropped.
pub(crate) async fn follow(shared: Weak<Shared>, mut followed: watch::Receiver<BTreeSet<Topic>>) {
    loop {
        let containers = followed.borrow_and_update().clone();
        let mut followers = JoinSet::new();
        for topic in containers {
            followers.spawn(pull(shared.clone(), topic));
        }
        if followed.changed().await.is_err() {
            return;
        }
    }
}

/// Follows `topic` in passes, each from its first event: a pass that fails is followed by
/// another after a wait that doubles from [`FIRST`] to [`LAST`], and the wait begins again at
/// [`FIRST`] once a pass has pulled every event the topic held when it began. Ends once the
/// component is dropped.
async fn pull(shared: Weak<Shared>, topic: Topic) {
    let mut failures = 0;
    loop {
        let Some(held) = shared.upgrade() else {
            return;
        };
        let Err(error) = pass(&held, &topic, &mut failures).await;
        drop(held);
        tracing::debug!(%topic, "following a container failed: {}", Report::new(&error));
        failures += 1;
        tokio::time::sleep(schema::backoff(FIRST, LAST, failures)).await;
    }
}

/// Pulls the blob of each event of `topic` from its first: those it holds, then each as it
/// arrives. Resets `failures`, the failed passes in a row, once it has pulled those it held.
///
/// # Errors
///
/// Returns the first error of the log or of a pull.
async fn pass(shared: &Shared, topic: &Topic, failures: &mut u32) -> Result<Infallible, Error> {
    let mut from = Offset::default();
    for event in history(shared, topic).await? {
        hold(shared, &event).await?;
        from = event.offset.next();
    }
    *failures = 0;
    loop {
        let event = shared.next(topic, from).await?;
        hold(shared, &event).await?;
        from = event.offset.next();
    }
}

/// Brings the blob `event` names into the store, pulled from the host of its author and then the
/// store hosts, where the store lacks it. An event that removes its object, or whose value is no
/// object, names no blob.
async fn hold(shared: &Shared, event: &Event) -> Result<(), Error> {
    let Some(Ok(object)) = event.value.as_deref().map(schema::decode::<Object>) else {
        return Ok(());
    };
    if shared.store.holds(object.hash).await? {
        return Ok(());
    }
    if shared.declaration().is_none() {
        return Err(Error::Undeclared);
    }
    let providers = shared.providers(Some(&event.author));
    shared.store.fetch(object.hash, &providers).await
}

/// Returns every event `topic` keeps, read as `blob`.
async fn history(shared: &Shared, topic: &Topic) -> Result<Vec<Event>, Error> {
    let mut events: Vec<Event> = Vec::new();
    loop {
        let from = events
            .last()
            .map_or_else(Offset::default, |event| event.offset.next());
        let page = shared.range(topic, from, PAGE).await?;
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
        let object = event.value.as_deref().map(schema::decode::<Object>);
        match object {
            Some(Ok(object)) => bound.insert(event.key, object),
            Some(Err(_)) | None => bound.remove(&event.key),
        };
    }
    bound
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(offset: u64, key: &str, value: Option<Vec<u8>>, host: &str) -> Event {
        Event {
            topic: Topic::from_static("app:files@1"),
            offset: offset.into(),
            key: key.to_owned(),
            value,
            author: schema::Principal::Component(schema::Placement {
                component: schema::Name::from_static("app"),
                host: host.parse().expect("a host's name"),
            }),
            time: 0,
        }
    }

    fn object(byte: u8) -> Object {
        Object {
            hash: Hash([byte; 32]),
            size: u64::from(byte),
        }
    }

    // A name is bound by its newest event, and unbound by a removal or a value that is no object.
    #[test]
    fn a_name_is_bound_by_its_newest_event() {
        let encoded = |byte| Some(schema::encode(&object(byte)));
        let events = [
            event(0, "a", encoded(1), "one"),
            event(1, "b", encoded(2), "one"),
            event(2, "a", encoded(3), "two"),
            event(3, "b", None, "one"),
            event(4, "c", encoded(4), "one"),
            event(5, "c", Some(b"no object".to_vec()), "one"),
        ];
        let expected = BTreeMap::from([("a".to_owned(), object(3))]);
        assert_eq!(bound(events), expected);
    }
}
