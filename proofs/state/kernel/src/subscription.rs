//! The exports the host calls as a topic grows: `incoming-handler`, handed each event of a topic
//! at least once, and `watcher`, told each change to a bucket.

use std::sync::Arc;
use std::time::Duration;

use wasmtime::component::Accessor;

use crate::bindings;
use crate::keyvalue::Bucket;
use crate::messaging::Message;
use crate::{Instance, Log, State};

/// The wait before a failed message is handed again, at first.
const BACKOFF: Duration = Duration::from_millis(10);

/// The wait before a failed message is handed again, at most.
const BACKOFF_LIMIT: Duration = Duration::from_secs(1);

/// Returns the instance's exports the host calls, and the log it reaches.
async fn guest(instance: &Instance<State>) -> wasmtime::Result<(bindings::Kernel, Log)> {
    let exports = instance.exports;
    instance
        .call(move |accessor: &Accessor<State>| {
            Box::pin(async move {
                accessor.with(|mut store| {
                    let guest = bindings::Kernel::new(&mut store, &exports)?;
                    Ok((guest, store.get().log.clone()))
                })
            })
        })
        .await?
}

/// Hands each event of `topic` to the instance's `incoming-handler` as a message, in order from
/// the first; a message the handler fails is handed again after a backoff that doubles from
/// [`BACKOFF`] to [`BACKOFF_LIMIT`]. Runs until the instance ends.
///
/// # Errors
///
/// Returns an error where the instance has ended, the handler traps, or `topic` is not declared.
pub async fn consume(instance: Arc<Instance<State>>, topic: String) -> wasmtime::Result<()> {
    let (guest, log) = guest(&instance).await?;
    let guest = Arc::new(guest);
    for offset in 0.. {
        let event = log.event(&topic, offset).await?;
        let mut backoff = BACKOFF;
        loop {
            let message = Message::received(topic.clone(), event.clone());
            let guest = Arc::clone(&guest);
            let handled = instance
                .call(move |accessor: &Accessor<State>| {
                    Box::pin(async move {
                        let message = accessor.with(|mut store| store.get().table.push(message))?;
                        guest
                            .locket_messaging_incoming_handler()
                            .call_handle(accessor, message)
                            .await
                    })
                })
                .await??;
            if handled.is_ok() {
                break;
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(BACKOFF_LIMIT);
        }
    }
    Ok(())
}

/// Tells the instance's `watcher` of each event of the bucket `topic`, in order from the first:
/// a value set, or a key deleted. Runs until the instance ends.
///
/// # Errors
///
/// Returns an error where the instance has ended, the watcher traps, or `topic` is not declared.
pub async fn watch(instance: Arc<Instance<State>>, topic: String) -> wasmtime::Result<()> {
    let (guest, log) = guest(&instance).await?;
    let guest = Arc::new(guest);
    for offset in 0.. {
        let event = log.event(&topic, offset).await?;
        // A bucket is its keys' events.
        let Some(key) = event.key else { continue };
        let (guest, topic) = (Arc::clone(&guest), topic.clone());
        instance
            .call(move |accessor: &Accessor<State>| {
                Box::pin(async move {
                    let bucket =
                        accessor.with(|mut store| store.get().table.push(Bucket::new(topic)))?;
                    let watcher = guest.locket_keyvalue_watcher();
                    match event.value {
                        Some(value) => watcher.call_on_set(accessor, bucket, key, value).await,
                        None => watcher.call_on_delete(accessor, bucket, key).await,
                    }
                })
            })
            .await??;
    }
    Ok(())
}
