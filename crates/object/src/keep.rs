//! The content a host with the role `object` keeps.
//!
//! The host keeps the content named by any event in the log for a container that the declaration
//! grants, and fetches that content from another host with the role if it is missing. It deletes
//! all other content once no event has named it for [`HELD`](crate::HELD) of the kernel's clock,
//! counted from the first collection that found it unnamed. The container's retention determines
//! which of its events the log contains; content named by an older event is kept while the log
//! contains that event. [`Unnamed::fold`] decides what a collection fetches and deletes, as a
//! function of what the collection observed.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, Weak};
use std::time::Duration;

use futures::{StreamExt as _, TryStreamExt as _};
use log::Log;
use object_store::ObjectStoreExt as _;
use object_store::path::Path;
use schema::TopicName;
use schema::log::{Start, Subscription};
use schema::object::Object;
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;

use crate::content::Chunks;
use crate::{COLLECT, Error, HELD, Shared};

/// The prefixes of the keys in a store: content by its hash, and writes in progress.
const PREFIXES: [&str; 2] = ["blake3", "staging"];

/// Reconciles this host's store with the content the log names, at each declaration and every
/// [`COLLECT`], if the host has the role `object`. Returns when the component is dropped.
pub(crate) async fn keep(
    shared: Weak<Shared>,
    mut declarations: watch::Receiver<Option<Arc<schema::declaration::Declaration>>>,
) {
    let mut every = tokio::time::interval(COLLECT);
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut unnamed = Unnamed::default();
    loop {
        tokio::select! {
            biased;
            _ = every.tick() => {}
            changed = declarations.changed() => {
                if changed.is_err() {
                    return;
                }
            }
        }
        let Some(shared) = shared.upgrade() else {
            return;
        };
        if !shared.keeper() {
            continue;
        }
        if let Err(error) = kept(&shared, &mut unnamed).await {
            tracing::debug!("failed to store objects: {}", schema::Report::new(&error));
        }
    }
}

/// A single change that a collection applies to a host's store.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Change {
    /// Fetches the content from another host with the role `object`.
    Fetch(Object),
    /// Deletes the key.
    Delete(String),
}

/// Each key in a store that no event names, and the time a collection first found it unnamed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Unnamed(BTreeMap<String, Duration>);

impl Unnamed {
    /// Folds in a collection at `now` of the kernel's clock, given the content named by the log's
    /// events and the keys in the store, and returns the fetches and deletions to perform.
    ///
    /// Each named key missing from the store is fetched. Each stored key that no event names is
    /// counted from the collection that first found it unnamed, and is deleted at every
    /// collection [`HELD`] or more after that one while the store still contains it. The fetches
    /// come first, then the deletions, each in key order.
    fn fold(
        &mut self,
        named: &BTreeMap<String, Object>,
        held: &BTreeSet<String>,
        now: Duration,
    ) -> Vec<Change> {
        let lacked = (named.iter()).filter(|(key, _)| !held.contains(*key));
        let fetches = lacked.map(|(_, object)| Change::Fetch(*object));
        let unnamed = (held.iter()).filter(|key| !named.contains_key(*key));
        let counted: BTreeMap<String, Duration> = unnamed
            .map(|key| (key.clone(), self.0.get(key).copied().unwrap_or(now)))
            .collect();
        let deletions = (counted.iter())
            .filter(|(_, since)| now.saturating_sub(**since) >= HELD)
            .map(|(key, _)| Change::Delete(key.clone()));
        let changes = fetches.chain(deletions).collect();
        self.0 = counted;
        changes
    }
}

/// Fetches the content the log names that is missing from the store, and deletes stored content
/// that no event has named for [`HELD`], as counted by `unnamed`.
async fn kept(shared: &Shared, unnamed: &mut Unnamed) -> Result<(), Error> {
    let declaration = shared.declaration().ok_or(Error::Undeclared)?;
    let mut named: BTreeMap<String, Object> = BTreeMap::new();
    for topic in declaration.containers() {
        for object in objects(shared, topic).await? {
            named.insert(object.key(), object);
        }
    }
    let store = shared.store();
    let mut held = BTreeSet::new();
    for prefix in PREFIXES {
        let mut listed = store.list(Some(&Path::from(prefix)));
        while let Some(meta) = listed.next().await {
            held.insert(meta.map_err(Error::Store)?.location.to_string());
        }
    }
    for change in unnamed.fold(&named, &held, shared.kernel.now()) {
        match change {
            Change::Fetch(object) => fetched(shared, &object).await?,
            Change::Delete(key) => store.delete(&Path::from(key)).await.map_err(Error::Store)?,
        }
    }
    Ok(())
}

/// Returns the object named by each event the log contains for `container`, read up to the first
/// bookmark. This includes every event, not only the newest event of each key.
async fn objects(shared: &Shared, container: &TopicName) -> Result<Vec<Object>, Error> {
    let every = Subscription::<Object, Log>::new(&shared.log, container, None, Start::All);
    let stood = async { every.await?.stood().await };
    let events = stood.await.map_err(Error::Log)?.into_iter();
    let objects = events.filter_map(|event| event.decode::<Object>().ok()?.value);
    Ok(objects.collect())
}

/// Copies `object`'s content into this host's store from another host with the role `object`.
async fn fetched(shared: &Shared, object: &Object) -> Result<(), Error> {
    let read = shared.read(object, (0, object.size)).await?;
    let chunks: Chunks = tokio_util::io::ReaderStream::new(read).boxed();
    let kept = shared
        .keep(chunks.map_err(io::Error::other).boxed())
        .await?;
    if kept.hash != object.hash {
        return Err(Error::Corrupt(object.hash));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::Duration;

    use schema::object::{Hash, Object};

    use super::{Change, Unnamed};
    use crate::{COLLECT, HELD};

    #[test]
    fn content_an_event_names_that_the_store_lacks_is_fetched() {
        let object = Object {
            hash: Hash::of(b"content"),
            size: 7,
        };
        let named = BTreeMap::from([(object.key(), object)]);
        let fetched = Unnamed::default().fold(&named, &BTreeSet::new(), Duration::ZERO);
        assert_eq!(fetched, vec![Change::Fetch(object)]);
    }

    #[test]
    fn named_content_is_kept_past_seven_days() {
        let object = Object {
            hash: Hash::of(b"content"),
            size: 7,
        };
        let named = BTreeMap::from([(object.key(), object)]);
        let held = BTreeSet::from([object.key()]);
        let mut unnamed = Unnamed::default();
        let folds = [Duration::ZERO, HELD + COLLECT].map(|now| unnamed.fold(&named, &held, now));
        assert_eq!(folds, [vec![], vec![]]);
    }

    #[test]
    fn content_no_event_names_is_deleted_seven_days_after_a_collection_first_finds_it_so() {
        let key = schema::object::key(&Hash::of(b"content"));
        let held = BTreeSet::from([key.clone()]);
        let mut unnamed = Unnamed::default();
        let times = [COLLECT, HELD, COLLECT + HELD];
        let folds = times.map(|now| unnamed.fold(&BTreeMap::new(), &held, now));
        assert_eq!(folds, [vec![], vec![], vec![Change::Delete(key)]]);
    }

    #[test]
    fn content_named_again_is_counted_from_nothing() {
        let object = Object {
            hash: Hash::of(b"content"),
            size: 7,
        };
        let named = BTreeMap::from([(object.key(), object)]);
        let held = BTreeSet::from([object.key()]);
        let mut unnamed = Unnamed::default();
        unnamed.fold(&BTreeMap::new(), &held, Duration::ZERO);
        unnamed.fold(&named, &held, COLLECT);
        unnamed.fold(&BTreeMap::new(), &held, COLLECT * 2);
        let folded = unnamed.fold(&BTreeMap::new(), &held, HELD);
        let counted = Unnamed(BTreeMap::from([(object.key(), COLLECT * 2)]));
        assert_eq!((folded, unnamed), (vec![], counted));
    }

    #[test]
    fn a_deletion_that_failed_is_decided_again() {
        let key = schema::object::key(&Hash::of(b"content"));
        let held = BTreeSet::from([key.clone()]);
        let mut unnamed = Unnamed::default();
        let times = [Duration::ZERO, HELD, HELD + COLLECT];
        let folds = times.map(|now| unnamed.fold(&BTreeMap::new(), &held, now));
        let deleted = vec![Change::Delete(key)];
        assert_eq!(folds, [vec![], deleted.clone(), deleted]);
    }

    #[test]
    fn a_write_in_flight_no_event_names_is_deleted_as_content_is() {
        let held = BTreeSet::from([String::from("staging/1-0")]);
        let mut unnamed = Unnamed::default();
        let folds = [Duration::ZERO, HELD].map(|now| unnamed.fold(&BTreeMap::new(), &held, now));
        let deleted = Change::Delete(String::from("staging/1-0"));
        assert_eq!(folds, [vec![], vec![deleted]]);
    }
}
