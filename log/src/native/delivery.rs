//! Delivery: each watcher of this host told the newest events of its topics, each consumer whose
//! first host this is handed each event of its topic once, each through this kernel's
//! [`Instances`](super::Instances).
//!
//! A topic is read from its first event, page by page, then by waiting for the next. What is read
//! for a watcher waits in a [`Feed`] until the watcher is told it, and a newer event of its key
//! replaces it there, so a watcher is told the topic as it stands and then each change, never an
//! event a newer one has replaced.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use schema::declaration::{Declaration, Use};
use schema::log::{DeadLetter, Position, PositionKey};
use schema::native::LOG;
use schema::{Event as _, Name, Placement, Principal, Topic};
use tokio::sync::Notify;
use tokio_util::task::AbortOnDropHandle;

use super::{Instances, PAGE, lock};
use crate::{Error, Event, Log, Offset, Put, When};

/// The times a consumer's handler fails an event before it is passed over.
const ATTEMPTS: u32 = 5;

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
    /// Whether nothing more is read.
    ended: bool,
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

    /// Returns the oldest event waiting, once one is; `None` once none waits and nothing more is
    /// read.
    async fn pop(&self) -> Option<Event> {
        loop {
            {
                let mut pending = lock(&self.pending);
                if let Some((offset, event)) = pending.events.pop_first() {
                    let key = (event.topic.clone(), event.key.clone());
                    if pending.newest.get(&key) == Some(&offset) {
                        pending.newest.remove(&key);
                    }
                    return Some(event);
                }
                if pending.ended {
                    return None;
                }
            }
            self.ready.notified().await;
        }
    }
}

/// Feeds `feed` each event of `topic` from the first, as `log`'s author reads it. Returns where
/// the log refuses the reading.
async fn tail(log: Log, topic: Topic, feed: Arc<Feed>) {
    let mut from = Offset::default();
    let mut failed = 0;
    loop {
        match read(&log, &topic, from).await {
            Ok(events) => {
                failed = 0;
                for event in events {
                    from = event.offset.next();
                    feed.push(event);
                }
            }
            Err(error) if error.is_transient() => wait(&mut failed).await,
            Err(_) => return,
        }
    }
}

/// Returns the events of `topic` from `from`: a page of them, or the next once there is one.
async fn read(log: &Log, topic: &Topic, from: Offset) -> crate::Result<Vec<Event>> {
    let page = log.range(topic, from, PAGE).await?;
    if !page.is_empty() {
        return Ok(page);
    }
    Ok(vec![log.next(topic, from).await?])
}

/// A delivery this host makes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Delivery {
    /// To a watcher, of the topics its grant lets it watch.
    Watcher {
        component: Name,
        grants: BTreeMap<Topic, BTreeSet<Use>>,
    },
    /// To a consumer, of one topic.
    Consumer { component: Name, topic: Topic },
}

/// The deliveries this host makes, each a task.
#[derive(Default)]
pub(super) struct Deliveries(BTreeMap<Delivery, Task>);

impl Deliveries {
    /// Makes the deliveries `declaration` states for `host`, and only those, through
    /// `instances` and `log`.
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
            let instances = instances.clone();
            let of = |component: &Name| {
                log.by(Principal::Component(Placement {
                    component: component.clone(),
                    host: host.clone(),
                }))
            };
            let task = match delivery.clone() {
                Delivery::Watcher { component, grants } => {
                    let log = of(&component);
                    tokio::spawn(watcher(instances, log, component, grants))
                }
                Delivery::Consumer { component, topic } => {
                    let logs = (of(&component), of(&Name::from_static(LOG)));
                    tokio::spawn(consumer(instances, logs, component, topic))
                }
            };
            self.0.insert(delivery, Task::new(task));
        }
    }
}

/// Returns the deliveries `declaration` states for `host`: to each component it places there that
/// watches a topic, and to each that consumes one and lists `host` first.
fn wanted(declaration: &Declaration, host: &str) -> BTreeSet<Delivery> {
    let mut wanted = BTreeSet::new();
    for (name, component) in &declaration.components {
        if !component.runs_on(host) {
            continue;
        }
        let topics = &component.grants.topics;
        if topics.values().any(|uses| uses.contains(&Use::Watch)) {
            wanted.insert(Delivery::Watcher {
                component: name.clone(),
                grants: topics.clone(),
            });
        }
        if component.hosts.first().is_some_and(|first| first == host) {
            let consumed = topics
                .iter()
                .filter(|(_, uses)| uses.contains(&Use::Consume));
            for (topic, _) in consumed {
                wanted.insert(Delivery::Consumer {
                    component: name.clone(),
                    topic: topic.clone(),
                });
            }
        }
    }
    wanted
}

/// Tells the watcher `component` each newest event of each topic `grants` lets it watch, one at a
/// time, as `log`, the watcher's, reads them; tells again, after a wait, an event whose call
/// failed.
async fn watcher(
    instances: Arc<dyn Instances>,
    log: Log,
    component: Name,
    grants: BTreeMap<Topic, BTreeSet<Use>>,
) {
    let feed = Arc::new(Feed::default());
    let watched = grants
        .into_iter()
        .filter(|(_, uses)| uses.contains(&Use::Watch));
    let _tails: Vec<Task> = watched
        .map(|(topic, _)| {
            let (log, feed) = (log.clone(), feed.clone());
            Task::new(tokio::spawn(tail(log, topic, feed)))
        })
        .collect();
    let mut failed = 0;
    while let Some(event) = feed.pop().await {
        match instances.tell(&component, event.clone()).await {
            Ok(()) => failed = 0,
            Err(_) => {
                feed.restore(event);
                wait(&mut failed).await;
            }
        }
    }
}

/// Hands the consumer `component` each event of `topic` that holds a value, in order, from its
/// position, reading the topic as the consumer's log and keeping the position as `log`'s, both
/// of `logs`; reads its position again after a failure of the log.
async fn consumer(instances: Arc<dyn Instances>, logs: (Log, Log), component: Name, topic: Topic) {
    let mut failed = 0;
    loop {
        if let Err(error) = consume(&*instances, &logs, &component, &topic, &mut failed).await {
            tracing::debug!(%component, %topic, %error, "consuming paused");
        }
        wait(&mut failed).await;
    }
}

/// Hands each event from the consumer's position until the log fails; an event whose handler
/// fails [`ATTEMPTS`] times is recorded on `locket:dead-letter` and passed over. Each event
/// handled appends the position, conditional on the one read. `failed` counts the failures in a
/// row, from those before.
async fn consume(
    instances: &dyn Instances,
    (reader, log): &(Log, Log),
    component: &Name,
    topic: &Topic,
    failed: &mut u32,
) -> crate::Result<()> {
    let key = PositionKey {
        consumer: component.clone(),
        topic: topic.clone(),
    }
    .to_string();
    let read = log.get(&Position::TOPIC, &key).await?;
    let mut held = read
        .as_ref()
        .map_or(When::Absent, |event| When::At(event.offset));
    let position = read.and_then(|event| event.value);
    let position = position
        .map(|value| schema::decode::<Position>(&value))
        .transpose();
    let position = position.map_err(|error| Error::Store(std::io::Error::other(error)))?;
    let mut from = position.map_or(Offset::default(), |position| {
        Offset::from(position.offset).next()
    });
    loop {
        let event = reader.next(topic, from).await?;
        from = event.offset.next();
        if event.value.is_none() {
            continue;
        }
        let mut failures = 0;
        let passed = loop {
            match instances.hand(component, event.clone()).await {
                Ok(Ok(())) => break None,
                Ok(Err(reason)) => {
                    failures += 1;
                    if failures == ATTEMPTS {
                        break Some(reason);
                    }
                }
                Err(_) => {}
            }
            wait(failed).await;
        };
        *failed = 0;
        let mut puts = Vec::new();
        if let Some(reason) = passed {
            let dead = DeadLetter {
                consumer: component.clone(),
                topic: topic.clone(),
                offset: event.offset.into(),
                reason,
            };
            puts.push(Put {
                topic: DeadLetter::TOPIC,
                key: dead.key().to_string(),
                value: Some(schema::encode(&dead)),
                when: None,
            });
        }
        let handled = Position {
            consumer: component.clone(),
            topic: topic.clone(),
            offset: event.offset.into(),
        };
        puts.push(Put {
            topic: Position::TOPIC,
            key: key.clone(),
            value: Some(schema::encode(&handled)),
            when: Some(held),
        });
        let appended = log.append(puts).await?;
        held = When::At(Offset::from(u64::from(appended.end) - 1));
    }
}
