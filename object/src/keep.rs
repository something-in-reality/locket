//! What a host of the role `object` keeps: the content the newest object of every container the
//! declaration grants names, fetched from another host of the role where it lacks it; and nothing
//! else once it is older than [`HELD`](crate::HELD). The difference of what is named and what
//! is held is [`diff`]'s, one change per key.

use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use futures::{StreamExt as _, TryStreamExt as _};
use object_store::ObjectStoreExt as _;
use object_store::path::Path;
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
    loop {
        tokio::select! {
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
        if let Err(error) = kept(&shared).await {
            tracing::debug!("objects not kept: {}", schema::Report::new(&error));
        }
    }
}

/// Fetches the content the log names that the store lacks, and deletes what it holds that no
/// event names once it is older than [`HELD`].
async fn kept(shared: &Shared) -> Result<(), Error> {
    let declaration = shared.declaration().ok_or(Error::Undeclared)?;
    let mut named: BTreeMap<String, Object> = BTreeMap::new();
    for topic in declaration.containers() {
        let table = shared
            .log
            .table::<Object>(topic)
            .await
            .map_err(Error::Log)?;
        let table = table.borrow();
        for (_, event) in table.iter() {
            if let Some(object) = &event.value {
                named.insert(object.key(), *object);
            }
        }
    }
    let store = shared.store();
    let mut held = BTreeMap::new();
    for prefix in PREFIXES {
        let mut listed = store.list(Some(&Path::from(prefix)));
        while let Some(meta) = listed.next().await {
            let meta = meta.map_err(Error::Store)?;
            held.insert(meta.location.to_string(), meta.last_modified.timestamp());
        }
    }
    let resource = |key: &String| Resource {
        kind: KIND.to_owned(),
        name: key.clone(),
        state: String::new(),
    };
    let stated = named.keys().map(resource).collect();
    let holding = held.keys().map(resource).collect();
    let old = now().saturating_sub(HELD.as_secs());
    for change in diff(stated, holding) {
        match change {
            Change::Create(resource) => {
                if let Some(object) = named.get(&resource.name) {
                    fetched(shared, object).await?;
                }
            }
            Change::Delete(resource) => {
                let written = held.get(&resource.name).copied().unwrap_or_default();
                if u64::try_from(written).unwrap_or_default() < old {
                    let key = Path::from(resource.name);
                    store.delete(&key).await.map_err(Error::Store)?;
                }
            }
            Change::Update(_) | Change::Replace(_) => {}
        }
    }
    Ok(())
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

/// Returns the seconds since the Unix epoch.
fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs())
}
