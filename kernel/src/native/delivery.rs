//! Delivery: each watcher of a host's kernel told the newest events of its topics through its
//! export `locket:keyvalue/watcher` ([`log::tell`]), each from a task of its own.
//!
//! The watchers are those the declaration the kernel applies places on its host, each a
//! component granted [`Use::Watch`] of a topic. A topic is read by [`log::Log::subscribe`] from
//! its first event, as the watcher reads it. What is read for a watcher waits in a [`Feed`] until
//! the watcher is told it, and a newer event of its key replaces it there, so a watcher is told
//! the topic as it stands and then each change, one at a time, never an event a newer one has
//! replaced. An event whose call fails is told again after a wait, unless a newer event of its
//! key was read since.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use log::{Item, Offset, Record};
use schema::declaration::{Declaration, Use};
use schema::{Name, Placement, Principal, TopicName};
use tokio::sync::{Notify, watch};
use tokio_util::task::AbortOnDropHandle;
use wasmtime::component::{Accessor, Instance};

use crate::inner::Inner;
use crate::state::State;

/// The first wait after a failure.
const FIRST: Duration = Duration::from_millis(100);

/// The longest wait after a failure.
const LONGEST: Duration = Duration::from_secs(10);

/// A task, aborted when this is dropped.
type Task = AbortOnDropHandle<()>;

/// Tells the watchers each declaration of `declarations` places on `host`, and only those, through
/// the instances of `inner`, each reading as itself through `log`. Returns once the kernel is
/// dropped.
pub(crate) async fn deliver(
    inner: Weak<Inner>,
    log: log::Component,
    host: Name,
    mut declarations: watch::Receiver<Option<Arc<Declaration>>>,
) {
    let mut watchers: BTreeMap<Watcher, Task> = BTreeMap::new();
    loop {
        let declaration = declarations.borrow_and_update().clone();
        let wanted =
            declaration.map_or_else(BTreeSet::new, |declaration| wanted(&declaration, &host));
        watchers.retain(|watcher, _| wanted.contains(watcher));
        for watcher in wanted {
            if watchers.contains_key(&watcher) {
                continue;
            }
            let log = log.log(Principal::Component(Placement {
                component: watcher.component.clone(),
                host: host.clone(),
            }));
            let task = tokio::spawn(tell(inner.clone(), log, watcher.clone()));
            watchers.insert(watcher, Task::new(task));
        }
        if declarations.changed().await.is_err() {
            return;
        }
    }
}

/// A watcher a kernel tells, with the topics its grant lets it use.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Watcher {
    component: Name,
    grants: BTreeMap<TopicName, BTreeSet<Use>>,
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
/// `log`, the watcher's, reads them, through its instance of `inner`; tells again, after a wait,
/// an event whose call failed. Returns once the kernel is dropped.
async fn tell(inner: Weak<Inner>, log: log::Log, watcher: Watcher) {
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
        let sent = event.clone();
        let Some(held) = inner.upgrade() else {
            return;
        };
        let call = held.instance(watcher.component.as_str(), move |accessor, instance| {
            told(accessor, instance, sent)
        });
        let told = call.await;
        drop(held);
        match told {
            Ok(()) => failed = 0,
            Err(_) => {
                feed.restore(event);
                wait(&mut failed).await;
            }
        }
    }
}

/// Tells the watcher `instance` `event` through its export, as [`log::tell`] does.
fn told(
    accessor: &Accessor<State>,
    instance: Instance,
    event: Record,
) -> BoxFuture<'_, wasmtime::Result<()>> {
    Box::pin(log::tell(accessor, instance, State::table, event))
}

/// Feeds `feed` each event of `topic` from the first, as `log`'s author reads it; subscribes
/// again after the last event fed once a transient failure ends the subscription. Returns where
/// the log refuses the reading.
async fn tail(log: log::Log, topic: TopicName, feed: Arc<Feed>) {
    let mut from = Offset::default();
    let mut failed = 0;
    loop {
        let mut events = pin!(log.subscribe(&topic, from));
        while let Some(item) = events.next().await {
            match item {
                Ok(Item::Record(event)) => {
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

/// Counts one more failure in a row of those `failed` counts, and waits the
/// [`backoff`](crate::instance::backoff) after it: from [`FIRST`] up to [`LONGEST`].
async fn wait(failed: &mut u32) {
    *failed += 1;
    tokio::time::sleep(crate::instance::backoff(FIRST, LONGEST, *failed)).await;
}

/// The events read and not yet told: the newest of each key of each topic, by offset.
#[derive(Default)]
struct Feed {
    pending: Mutex<Pending>,
    ready: Notify,
}

#[derive(Default)]
struct Pending {
    events: BTreeMap<Offset, Record>,
    /// The offset of each key's event in `events`.
    newest: HashMap<(TopicName, String), Offset>,
}

impl Feed {
    /// Adds `event`, in place of the event of its key it replaces.
    fn push(&self, event: Record) {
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
    fn restore(&self, event: Record) {
        let key = (event.topic.clone(), event.key.clone());
        if !lock(&self.pending).newest.contains_key(&key) {
            self.push(event);
        }
    }

    /// Returns the oldest event waiting, once one is.
    async fn pop(&self) -> Record {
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

/// Returns the guard of `mutex`, whose state every holder leaves whole.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
