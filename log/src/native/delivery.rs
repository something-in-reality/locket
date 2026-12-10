//! Delivery: each watcher of this host told the newest events of its topics through this kernel's
//! [`Instances`](super::Instances).
//!
//! A topic is read by [`Log::subscribe`] from its first event. What is read for a watcher waits in
//! a [`Feed`] until the watcher is told it, and a newer event of its key replaces it there, so a
//! watcher is told the topic as it stands and then each change, never an event a newer one has
//! replaced.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt as _;
use schema::declaration::{Declaration, Use};
use schema::{Name, Placement, Principal, Topic};
use tokio::sync::Notify;
use tokio_util::task::AbortOnDropHandle;

use super::{Instances, lock};
use crate::{Event, Item, Log, Offset};

/// The first wait after a failure.
const FIRST: Duration = Duration::from_millis(100);

/// The longest wait after a failure.
const LONGEST: Duration = Duration::from_secs(10);

/// A task, aborted when this is dropped.
type Task = AbortOnDropHandle<()>;

/// Counts one more failure in a row of those `failed` counts, and waits the [`backoff`] after
/// it: from [`FIRST`] up to [`LONGEST`].
///
/// [`backoff`]: schema::backoff
async fn wait(failed: &mut u32) {
    *failed += 1;
    tokio::time::sleep(schema::backoff(FIRST, LONGEST, *failed)).await;
}

/// The events read and not yet told: the newest of each key of each topic, by offset.
#[derive(Default)]
struct Feed {
    pending: Mutex<Pending>,
    ready: Notify,
}

#[derive(Default)]
struct Pending {
    events: BTreeMap<Offset, Event>,
    /// The offset of each key's event in `events`.
    newest: HashMap<(Topic, String), Offset>,
}

impl Feed {
    /// Adds `event`, in place of the event of its key it replaces.
    fn push(&self, event: Event) {
        let mut pending = lock(&self.pending);
        let key = (event.topic.clone(), event.key.clone());
        if let Some(replaced) = pending.newest.insert(key, event.offset) {
            pending.events.remove(&replaced);
        }
        pending.events.insert(event.offset, event);
        drop(pending);
        self.ready.notify_one();
    }

    /// Puts back `event`, which was not told, unless a newer event of its key was read since.
    fn restore(&self, event: Event) {
        let key = (event.topic.clone(), event.key.clone());
        if !lock(&self.pending).newest.contains_key(&key) {
            self.push(event);
        }
    }

    /// Returns the oldest event waiting, once one is.
    async fn pop(&self) -> Event {
        loop {
            {
                let mut pending = lock(&self.pending);
                if let Some((offset, event)) = pending.events.pop_first() {
                    let key = (event.topic.clone(), event.key.clone());
                    if pending.newest.get(&key) == Some(&offset) {
                        pending.newest.remove(&key);
                    }
                    return event;
                }
            }
            self.ready.notified().await;
        }
    }
}

/// Feeds `feed` each event of `topic` from the first, as `log`'s author reads it; subscribes
/// again after the last event fed once a transient failure ends the subscription. Returns where
/// the log refuses the reading.
async fn tail(log: Log, topic: Topic, feed: Arc<Feed>) {
    let mut from = Offset::default();
    let mut failed = 0;
    loop {
        let mut events = pin!(log.subscribe(&topic, from));
        while let Some(item) = events.next().await {
            match item {
                Ok(Item::Event(event)) => {
                    failed = 0;
                    from = event.offset.next();
                    feed.push(event);
                }
                Ok(Item::Live) => {}
                Err(error) if error.is_transient() => break,
                Err(_) => return,
            }
        }
        wait(&mut failed).await;
    }
}

/// A watcher this host tells, with the topics its grant lets it use.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Watcher {
    component: Name,
    grants: BTreeMap<Topic, BTreeSet<Use>>,
}

/// The watchers this host tells, each a task.
#[derive(Default)]
pub(super) struct Deliveries(BTreeMap<Watcher, Task>);

impl Deliveries {
    /// Tells the watchers `declaration` places on `host`, and only those, through `instances`,
    /// reading as each watcher through `log`.
    pub(super) fn bring(
        &mut self,
        declaration: &Declaration,
        host: &Name,
        instances: &Arc<dyn Instances>,
        log: &Log,
    ) {
        let wanted = wanted(declaration, host);
        self.0.retain(|delivery, _| wanted.contains(delivery));
        for delivery in wanted {
            if self.0.contains_key(&delivery) {
                continue;
            }
            let log = log.by(Principal::Component(Placement {
                component: delivery.component.clone(),
                host: host.clone(),
            }));
            let task = tokio::spawn(watcher(instances.clone(), log, delivery.clone()));
            self.0.insert(delivery, Task::new(task));
        }
    }
}

/// Returns the watchers `declaration` places on `host`: each component there that watches a
/// topic.
fn wanted(declaration: &Declaration, host: &str) -> BTreeSet<Watcher> {
    declaration
        .components
        .iter()
        .filter(|(_, component)| component.runs_on(host))
        .filter(|(_, component)| {
            let mut uses = component.grants.topics.values();
            uses.any(|uses| uses.contains(&Use::Watch))
        })
        .map(|(name, component)| Watcher {
            component: name.clone(),
            grants: component.grants.topics.clone(),
        })
        .collect()
}

/// Tells `watcher` each newest event of each topic its grant lets it watch, one at a time, as
/// `log`, the watcher's, reads them; tells again, after a wait, an event whose call failed.
async fn watcher(instances: Arc<dyn Instances>, log: Log, watcher: Watcher) {
    let feed = Arc::new(Feed::default());
    let watched = watcher
        .grants
        .into_iter()
        .filter(|(_, uses)| uses.contains(&Use::Watch));
    let _tails: Vec<Task> = watched
        .map(|(topic, _)| {
            let (log, feed) = (log.clone(), feed.clone());
            Task::new(tokio::spawn(tail(log, topic, feed)))
        })
        .collect();
    let mut failed = 0;
    loop {
        let event = feed.pop().await;
        match instances.tell(&watcher.component, event.clone()).await {
            Ok(()) => failed = 0,
            Err(_) => {
                feed.restore(event);
                wait(&mut failed).await;
            }
        }
    }
}
