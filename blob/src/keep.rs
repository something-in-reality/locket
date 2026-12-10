//! What a store host keeps: the blobs the newest objects of every container the declaration
//! grants name, each pulled as its event arrives from the host of the event's author, and the
//! components of the newest declaration.

use std::collections::{BTreeSet, HashSet};
use std::sync::Weak;
use std::time::Duration;

use log::{Event, Offset, Table};
use schema::blob::Object;
use schema::declaration::Declaration;
use schema::{Hash, Report, Topic};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use crate::store::Protect;
use crate::{Error, Shared, lock};

/// The wait after a follower first fails.
const FIRST: Duration = Duration::from_secs(1);

/// The longest wait after a follower fails.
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
/// store host; on a store host, those the tables of every container the declaration grants name,
/// and the newest declaration's components.
///
/// # Errors
///
/// Returns [`Error::Undeclared`] where the kernel holds no declaration, and [`Error::Unread`]
/// where a container's table is not yet read whole.
fn kept(shared: &Shared) -> Result<HashSet<Hash>, Error> {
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
    let tables = lock(&shared.tables);
    for topic in followed(&declaration, host) {
        let table = tables.get(&topic).ok_or(Error::Unread(topic))?;
        let table = table.borrow();
        let named = table.iter().filter_map(|(_, event)| event.value.as_ref());
        kept.extend(named.map(|object| object.hash));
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
        let protected = match shared.store.expire().await {
            Ok(()) => kept(&shared),
            Err(error) => Err(error),
        };
        if let Err(error) = &protected {
            tracing::debug!("the collector skips its sweep: {}", Report::new(&error));
        }
        drop(answer.send(protected.ok()));
    }
}

/// Follows each container `followed` holds, and pulls each blob its table names that the store
/// lacks; starts again as `followed` changes, and ends once its sender is dropped.
pub(crate) async fn follow(shared: Weak<Shared>, mut followed: watch::Receiver<BTreeSet<Topic>>) {
    loop {
        let containers = followed.borrow_and_update().clone();
        if let Some(held) = shared.upgrade() {
            lock(&held.tables).retain(|topic, _| containers.contains(topic));
        }
        let mut followers = JoinSet::new();
        for topic in containers {
            followers.spawn(pull(shared.clone(), topic));
        }
        if followed.changed().await.is_err() {
            return;
        }
    }
}

/// Follows `topic` as its table: reads it, records the table for [`kept`], and pulls the blob of
/// each event folded in, those the table holds first and then each as it arrives. A failure is
/// followed by another attempt after a wait that doubles from [`FIRST`] to [`LAST`], and begins
/// again at [`FIRST`] once the events folded are pulled. Ends once the component is dropped.
async fn pull(shared: Weak<Shared>, topic: Topic) {
    let mut failures = 0;
    loop {
        let Some(held) = shared.upgrade() else {
            return;
        };
        let table = held.log.table::<Object>(&topic).await;
        drop(held);
        match table {
            Ok(table) => pass(&shared, &topic, table, &mut failures).await,
            Err(error) => {
                let error = Error::Log(error);
                tracing::debug!(%topic, "reading a container failed: {}", Report::new(&error));
            }
        }
        failures += 1;
        tokio::time::sleep(schema::backoff(FIRST, LAST, failures)).await;
    }
}

/// Records `table` as `topic`'s, and pulls the blob of each event it folds in, from those it
/// holds; resets `failures`, the failed attempts in a row, once those folded are pulled. Returns
/// once a pull fails, or the table no longer follows its topic.
async fn pass(
    shared: &Weak<Shared>,
    topic: &Topic,
    mut table: watch::Receiver<Table<Object>>,
    failures: &mut u32,
) {
    let mut from = Offset::default();
    loop {
        let Some(held) = shared.upgrade() else {
            return;
        };
        lock(&held.tables).insert(topic.clone(), table.clone());
        let (fresh, end) = {
            let table = table.borrow_and_update();
            let fresh: Vec<Event<Object>> = table
                .iter()
                .filter(|(_, event)| event.offset >= from)
                .map(|(_, event)| event.clone())
                .collect();
            (fresh, table.end())
        };
        for event in &fresh {
            if let Err(error) = hold(&held, event).await {
                tracing::debug!(%topic, "pulling a container's blob failed: {}", Report::new(&error));
                return;
            }
        }
        drop(held);
        from = end;
        *failures = 0;
        if table.changed().await.is_err() {
            return;
        }
    }
}

/// Brings the blob `event` names into the store, pulled from the host of its author and then the
/// store hosts, where the store lacks it.
async fn hold(shared: &Shared, event: &Event<Object>) -> Result<(), Error> {
    let Some(object) = &event.value else {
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
