//! What a host of the role `object` keeps: the content any event the log holds of a container the
//! declaration grants names, fetched from another host of the role where it lacks it; and nothing
//! else once no event has named it for [`HELD`](crate::HELD) of the kernel's clock, counted from
//! the first collection that found it unnamed. What the log holds of a container is its
//! retention's; content an older event names is kept while the log holds that event. The
//! difference of what is named and what is held is [`diff`]'s, one change per key.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, Weak};
use std::time::Duration;

use futures::{StreamExt as _, TryStreamExt as _};
use object_store::ObjectStoreExt as _;
use object_store::path::Path;
use schema::TopicName;
use schema::log::{Item, Record, Start};
use schema::object::Object;
use schema::provider::{Change, Resource, diff};
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;

use crate::content::Chunks;
use crate::{COLLECT, Error, HELD, Shared};

/// The kind of a key a store holds, as [`diff`] compares them.
const KIND: &str = "object";

/// The prefixes of the keys a store holds: content by its hash, and writes in flight.
const PREFIXES: [&str; 2] = ["blake3", "staging"];

/// Brings this host's store to what the log names at each declaration and each [`COLLECT`],
/// where it is of the role `object`. Ends once the component is dropped.
pub(crate) async fn keep(
    shared: Weak<Shared>,
    mut declarations: watch::Receiver<Option<Arc<schema::declaration::Declaration>>>,
) {
    let mut every = tokio::time::interval(COLLECT);
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut unnamed = Unnamed::new();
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
            tracing::debug!("objects not kept: {}", schema::Report::new(&error));
        }
    }
}

/// Each key a store holds that no event names, and when a collection first found it so.
type Unnamed = BTreeMap<String, Duration>;

/// Fetches the content the log names that the store lacks, and deletes what it holds that no
/// event has named for [`HELD`], as `unnamed` counts it.
async fn kept(shared: &Shared, unnamed: &mut Unnamed) -> Result<(), Error> {
    let declaration = shared.declaration().ok_or(Error::Undeclared)?;
    let mut named: BTreeMap<String, Object> = BTreeMap::new();
    for topic in declaration.containers() {
        for object in objects(shared, topic).await? {
            named.insert(object.key(), object);
        }
    }
    let store = shared.store();
    let mut held = Vec::new();
    for prefix in PREFIXES {
        let mut listed = store.list(Some(&Path::from(prefix)));
        while let Some(meta) = listed.next().await {
            held.push(meta.map_err(Error::Store)?.location.to_string());
        }
    }
    let resource = |key: &String| Resource {
        kind: KIND.to_owned(),
        name: key.clone(),
        state: String::new(),
    };
    let stated = named.keys().map(resource).collect();
    let holding = held.iter().map(resource).collect();
    let now = shared.kernel.now();
    let changes = diff(stated, holding);
    let deleted: BTreeSet<&str> = (changes.iter())
        .filter_map(|change| match change {
            Change::Delete(resource) => Some(resource.name.as_str()),
            _ => None,
        })
        .collect();
    unnamed.retain(|key, _| deleted.contains(key.as_str()));
    for change in changes {
        match change {
            Change::Create(resource) => {
                if let Some(object) = named.get(&resource.name) {
                    fetched(shared, object).await?;
                }
            }
            Change::Delete(resource) => {
                let since = *unnamed.entry(resource.name.clone()).or_insert(now);
                if now.saturating_sub(since) >= HELD {
                    unnamed.remove(&resource.name);
                    let key = Path::from(resource.name);
                    store.delete(&key).await.map_err(Error::Store)?;
                }
            }
            Change::Update(_) | Change::Replace(_) => {}
        }
    }
    Ok(())
}

/// Returns the object each event the log holds of `container` names: every event, not each key's
/// newest alone, read up to the first bookmark.
async fn objects(shared: &Shared, container: &TopicName) -> Result<Vec<Object>, Error> {
    let mut items = shared.log.subscription(container, None, Start::All);
    let mut objects = Vec::new();
    loop {
        match items.next().await {
            Some(Ok(Item::Event(event))) => {
                if let Ok(Record {
                    value: Some(object),
                    ..
                }) = event.decode::<Object>()
                {
                    objects.push(object);
                }
            }
            Some(Ok(Item::Bookmark(_))) => return Ok(objects),
            Some(Err(error)) => return Err(Error::Log(error)),
            None => {
                let ended = String::from("the subscription has ended");
                return Err(Error::Log(log::Error::Rejected(ended)));
            }
        }
    }
}

/// Brings `object`'s content into this host's store from another host of the role `object`.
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
