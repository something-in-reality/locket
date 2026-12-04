//! An app's watcher: each entry of a bucket it watches handed to its `wasi:keyvalue/watcher`, in
//! order, one at a time, its writes committed with the entry's position.
//!
//! The entries a watcher writes to buckets while it handles an entry are committed with the entry's
//! position in one batch, or not at all. The position is the entry of key `<topic>` in the app's
//! own topic `<app>`, which no bucket names. A handler that traps, or whose `increment` read a
//! value another writer changed before the commit, is handed the entry again, as is the entry being
//! handled when the runner stops. Its writes to a container are committed as it makes them.
//!
//! A commit whose answer the log loses is not known to have failed: after a backoff the watcher
//! reads its position again from its fold of `<app>`. An entry whose batch the log stored but
//! the fold has not yet received is handed again and its writes committed a second time, each
//! `increment` adding again.

use std::sync::Arc;
use std::time::Duration;

use client::Bytes;
use client::identity::Report;
use client::log::{self, Entry, Offset, Topic};
use client::net::Backoff;
use futures_util::StreamExt as _;
use tokio::sync::watch;

use crate::HANDLE;
use crate::engine::Engine;
use crate::keyvalue::{Pending, Shared, Uncommitted, WatchServicePre};
use crate::state::{Context, State};

/// The waits before an entry is handed again after a failure: from a second, doubling up to five
/// minutes.
const BACKOFF: Backoff = Backoff::new(Duration::from_secs(1), Duration::from_mins(5));

/// Hands each entry of `topic` after its position to `context`'s app, until `stop` is set; then
/// returns between entries.
pub(crate) async fn watch(
    engine: Engine,
    pre: WatchServicePre<State>,
    context: Arc<Context>,
    topic: Topic,
    mut stop: watch::Receiver<bool>,
) {
    let app = context.name.clone();
    let mut backoff = BACKOFF;
    loop {
        let watched = follow(&engine, &pre, &context, &topic, &mut stop, &mut backoff);
        match watched.await {
            Ok(()) => return,
            Err(error) => {
                tracing::warn!(%app, %topic, error = %Report::new(&error), "watcher failed");
            }
        }
        let wait = tokio::time::sleep(backoff.next());
        tokio::select! {
            _ = stop.wait_for(|stop| *stop) => return,
            () = wait => {}
        }
    }
}

/// Hands each entry of `topic` after its position to the app, and returns once `stop` is set, or
/// with the log's error.
async fn follow(
    engine: &Engine,
    pre: &WatchServicePre<State>,
    context: &Arc<Context>,
    topic: &Topic,
    stop: &mut watch::Receiver<bool>,
    backoff: &mut Backoff,
) -> log::Result<()> {
    let positions = context.tables.open(context.name.as_str().parse()?).await?;
    let source = context.tables.open(topic.clone()).await?;
    let mut entries = source.table.entries(position(&positions, topic));
    loop {
        let next = tokio::select! {
            _ = stop.wait_for(|stop| *stop) => return Ok(()),
            next = entries.next() => next,
        };
        let Some(next) = next else {
            return Ok(());
        };
        let (offset, entry) = next?;
        let committed = Entry {
            key: topic.to_string(),
            value: Some(Bytes::copy_from_slice(&u64::from(offset).to_be_bytes())),
        };
        // An entry is handed again until its position is committed, which a commit whose answer
        // was lost may have done.
        while position(&positions, topic) < Some(offset) {
            let handled = handle(engine, pre, context, topic, &entry).await;
            let failure = match handled {
                Ok(pending) => {
                    let log = context.tables.log();
                    match pending
                        .commit(log, positions.clone(), committed.clone())
                        .await
                    {
                        Ok(()) => break,
                        Err(Uncommitted::Stale) => continue,
                        Err(Uncommitted::Log(error)) => Report::new(&error).to_string(),
                    }
                }
                Err(error) => format!("{error:#}"),
            };
            let app = &context.name;
            tracing::warn!(%app, %topic, %offset, error = failure, "failed to handle entry");
            tokio::time::sleep(backoff.next()).await;
        }
        backoff.reset();
    }
}

/// Returns the position of `topic`'s watcher, the offset of the last entry whose writes are
/// committed, as the app's fold of `positions` holds it.
fn position(positions: &Shared, topic: &Topic) -> Option<Offset> {
    let value = positions.table.get(topic.as_str())?;
    let bytes = <[u8; 8]>::try_from(value.as_ref()).ok()?;
    Some(Offset::from(u64::from_be_bytes(bytes)))
}

/// Hands `entry` of `topic` to a new instance of the app, and returns what it wrote.
async fn handle(
    engine: &Engine,
    pre: &WatchServicePre<State>,
    context: &Arc<Context>,
    topic: &Topic,
    entry: &Entry,
) -> wasmtime::Result<Pending> {
    let mut store = State::store(
        &engine.engine,
        Arc::clone(context),
        Some(Pending::default()),
    );
    let called = async {
        let service = pre.instantiate_async(&mut store).await?;
        let bucket = store.data_mut().watched(topic).await?;
        let watcher = service.wasi_keyvalue_watcher();
        match &entry.value {
            Some(value) => {
                watcher
                    .call_on_set(&mut store, bucket, &entry.key, value)
                    .await
            }
            None => watcher.call_on_delete(&mut store, bucket, &entry.key).await,
        }
    };
    tokio::time::timeout(HANDLE, called)
        .await
        .map_err(|_| wasmtime::format_err!("no answer within {HANDLE:?}"))??;
    Ok(store
        .into_data()
        .pending
        .expect("a watcher's store holds its writes"))
}
