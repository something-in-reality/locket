//! Delivery: each watcher of this host told the newest events of its topics, each consumer whose
//! first host this is handed each event of its topic once, and the topics as a stream of their
//! newest values for the kernel.
//!
//! A topic is read from its first event, page by page, then by waiting for the next. What is read
//! for a watcher waits in a [`Feed`] until the watcher is told it, and a newer event of its key
//! replaces it there, so a watcher is told the topic as it stands and then each change, never an
//! event a newer one has replaced.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::stream::BoxStream;
use kernel::Kernel;
use locket::Event as _;
use locket::declaration::{Declaration, Use};
use locket::log::{DeadLetter, Position};
use locket::native::LOG;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use super::bindings::exports::locket::keyvalue::watcher;
use super::bindings::exports::locket::messaging::incoming_handler;
use super::keyvalue::Bucket;
use super::messaging::Message;
use super::{Access, PAGE, lock};
use crate::{Error, Event, Log, Offset, Put, Topic, When};

/// The times a consumer's handler fails an event before it is passed over.
const ATTEMPTS: u32 = 5;

/// The first wait after a failure.
const FIRST: Duration = Duration::from_millis(100);

/// The longest wait after a failure.
const LONGEST: Duration = Duration::from_secs(10);

/// A task, aborted when this is dropped.
struct Task(JoinHandle<()>);

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A wait that doubles with each consecutive failure, from [`FIRST`] up to [`LONGEST`].
struct Backoff(Duration);

impl Backoff {
    fn new() -> Backoff {
        Backoff(FIRST)
    }

    /// Waits, and doubles the next wait.
    async fn wait(&mut self) {
        tokio::time::sleep(self.0).await;
        self.0 = (self.0 * 2).min(LONGEST);
    }

    fn reset(&mut self) {
        self.0 = FIRST;
    }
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
    newest: HashMap<(Topic, Option<String>), Offset>,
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

    /// Marks that nothing more is read.
    fn end(&self) {
        lock(&self.pending).ended = true;
        self.ready.notify_one();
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

/// Feeds `feed` each event of `topic` from the first, as `author` reads it, skipping those with
/// no key where `keyed`. Returns where the log refuses the reading.
async fn tail(log: Log, author: String, topic: Topic, feed: Arc<Feed>, keyed: bool) {
    let mut from = Offset::default();
    let mut backoff = Backoff::new();
    loop {
        match read(&log, &author, &topic, from).await {
            Ok(events) => {
                backoff.reset();
                for event in events {
                    from = event.offset.next();
                    if !keyed || event.key.is_some() {
                        feed.push(event);
                    }
                }
            }
            Err(error) if error.is_transient() => backoff.wait().await,
            Err(_) => return,
        }
    }
}

/// Returns the events of `topic` from `from`: a page of them, or the next once there is one.
async fn read(log: &Log, author: &str, topic: &Topic, from: Offset) -> crate::Result<Vec<Event>> {
    let page = log.range(author, topic, from, PAGE).await?;
    if !page.is_empty() {
        return Ok(page);
    }
    Ok(vec![log.next(author, topic, from).await?])
}

/// Returns each key's newest value of `topic`, first as it stands and then as it changes, as
/// `author` reads it; ends where the log refuses the reading.
pub(super) fn stream(
    log: Log,
    author: &str,
    topic: Topic,
) -> BoxStream<'static, (Option<String>, Option<Vec<u8>>)> {
    let feed = Arc::new(Feed::default());
    let fed = feed.clone();
    let author = author.to_owned();
    let tailing = Task(tokio::spawn(async move {
        tail(log, author, topic, fed.clone(), false).await;
        fed.end();
    }));
    Box::pin(futures::stream::unfold(
        (feed, tailing),
        |(feed, tailing)| async move {
            let event = feed.pop().await?;
            Some(((event.key, event.value), (feed, tailing)))
        },
    ))
}

/// Returns the newest event of `topic` with no key, as `author` reads it.
pub(super) async fn keyless(
    log: &Log,
    author: &str,
    topic: &Topic,
) -> crate::Result<Option<Event>> {
    let (mut from, mut newest) = (Offset::default(), None);
    loop {
        let page = log.range(author, topic, from, PAGE).await?;
        let Some(last) = page.last() else {
            return Ok(newest);
        };
        from = last.offset.next();
        newest = page
            .into_iter()
            .rfind(|event| event.key.is_none())
            .or(newest);
    }
}

/// A delivery this host makes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Delivery {
    /// To a watcher, of the topics its grant lets it watch.
    Watcher {
        component: String,
        grants: BTreeMap<String, BTreeSet<Use>>,
    },
    /// To a consumer, of one topic.
    Consumer { component: String, topic: String },
}

/// The deliveries this host makes, each a task.
#[derive(Default)]
pub(super) struct Deliveries(BTreeMap<Delivery, Task>);

impl Deliveries {
    /// Makes the deliveries `declaration` states for `host`, and only those.
    pub(super) fn bring(
        &mut self,
        declaration: &Declaration,
        host: &str,
        kernel: &Kernel,
        log: &Log,
    ) {
        let wanted = wanted(declaration, host);
        self.0.retain(|delivery, _| wanted.contains(delivery));
        for delivery in wanted {
            if self.0.contains_key(&delivery) {
                continue;
            }
            let (kernel, log) = (kernel.clone(), log.clone());
            let task = match delivery.clone() {
                Delivery::Watcher { component, grants } => {
                    tokio::spawn(watcher(kernel, log, component, grants))
                }
                Delivery::Consumer { component, topic } => match topic.parse() {
                    Ok(topic) => tokio::spawn(consumer(kernel, log, component, topic)),
                    Err(_) => continue,
                },
            };
            self.0.insert(delivery, Task(task));
        }
    }
}

/// Returns the deliveries `declaration` states for `host`: to each component it places there that
/// watches a topic, and to each that consumes one and lists `host` first.
fn wanted(declaration: &Declaration, host: &str) -> BTreeSet<Delivery> {
    let mut wanted = BTreeSet::new();
    for (name, component) in &declaration.components {
        if !component.hosts.iter().any(|placed| placed == host) {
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
/// time; tells again, after a wait, an event whose call failed.
async fn watcher(
    kernel: Kernel,
    log: Log,
    component: String,
    grants: BTreeMap<String, BTreeSet<Use>>,
) {
    let feed = Arc::new(Feed::default());
    let watched = grants.iter().filter(|(_, uses)| uses.contains(&Use::Watch));
    let _tails: Vec<Task> = watched
        .filter_map(|(topic, _)| topic.parse().ok())
        .map(|topic| {
            let (log, author, feed) = (log.clone(), component.clone(), feed.clone());
            Task(tokio::spawn(tail(log, author, topic, feed, true)))
        })
        .collect();
    let access = Access {
        author: component.clone(),
        grants: Arc::new(grants),
        log,
    };
    let mut backoff = Backoff::new();
    while let Some(event) = feed.pop().await {
        match tell(&kernel, &component, &access, event.clone()).await {
            Ok(()) => backoff.reset(),
            Err(_) => {
                feed.restore(event);
                backoff.wait().await;
            }
        }
    }
}

/// Tells `component`'s watcher of `event`: a value set, or a removal.
async fn tell(
    kernel: &Kernel,
    component: &str,
    access: &Access,
    event: Event,
) -> locket::Result<()> {
    let Some(key) = event.key else {
        return Ok(());
    };
    let (bucket, value) = (Bucket::new(access.clone(), event.topic), event.value);
    kernel
        .with(component, move |accessor, instance| {
            Box::pin(async move {
                let watcher = accessor.with(|mut store| {
                    let indices = watcher::GuestIndices::new(&instance.instance_pre(&store))?;
                    indices.load(&mut store, instance)
                })?;
                let bucket = accessor.with(|mut store| store.get().table().push(bucket))?;
                match value {
                    Some(value) => watcher.call_on_set(accessor, bucket, key, value).await,
                    None => watcher.call_on_delete(accessor, bucket, key).await,
                }
            })
        })
        .await
}

/// Hands the consumer `component` each event of `topic` that holds a value, in order, from its
/// position; reads its position again after a failure of the log.
async fn consumer(kernel: Kernel, log: Log, component: String, topic: Topic) {
    let mut backoff = Backoff::new();
    loop {
        if let Err(error) = consume(&kernel, &log, &component, &topic, &mut backoff).await {
            tracing::debug!(%component, %topic, %error, "consuming paused");
        }
        backoff.wait().await;
    }
}

/// Hands each event from the consumer's position until the log fails; an event whose handler
/// fails [`ATTEMPTS`] times is recorded on `locket:dead-letter` and passed over. Each event
/// handled appends the position, conditional on the one read.
async fn consume(
    kernel: &Kernel,
    log: &Log,
    component: &str,
    topic: &Topic,
    backoff: &mut Backoff,
) -> crate::Result<()> {
    let positions: Topic = Position::TOPIC.parse()?;
    let key = format!("{component} {topic}");
    let read = log.get(LOG, &positions, &key).await?;
    let mut held = read
        .as_ref()
        .map_or(When::Absent, |event| When::At(event.offset));
    let position = read.and_then(|event| event.value);
    let position = position
        .map(|value| locket::decode::<Position>(&value))
        .transpose();
    let position = position.map_err(|error| Error::Store(std::io::Error::other(error)))?;
    let mut from = position.map_or(Offset::default(), |position| {
        Offset::from(position.offset).next()
    });
    loop {
        let event = log.next(component, topic, from).await?;
        from = event.offset.next();
        let Some(data) = event.value.clone() else {
            continue;
        };
        let mut failures = 0;
        let passed = loop {
            match hand(kernel, component, &event, data.clone()).await {
                Ok(Ok(())) => break None,
                Ok(Err(reason)) => {
                    failures += 1;
                    if failures == ATTEMPTS {
                        break Some(reason);
                    }
                }
                Err(_) => {}
            }
            backoff.wait().await;
        };
        backoff.reset();
        let mut puts = Vec::new();
        if let Some(reason) = passed {
            let dead = DeadLetter {
                consumer: component.to_owned(),
                topic: topic.to_string(),
                offset: event.offset.into(),
                reason,
            };
            puts.push(Put {
                topic: DeadLetter::TOPIC.parse()?,
                key: Some(dead.key()),
                value: Some(locket::encode(&dead)),
                when: None,
            });
        }
        let handled = Position {
            consumer: component.to_owned(),
            topic: topic.to_string(),
            offset: event.offset.into(),
        };
        puts.push(Put {
            topic: positions.clone(),
            key: Some(key.clone()),
            value: Some(locket::encode(&handled)),
            when: Some(held),
        });
        let appended = log.append(LOG, puts).await?;
        held = When::At(Offset::from(u64::from(appended.end) - 1));
    }
}

/// Hands `event`, whose value is `data`, to `component`'s handler: `Ok(Err)` with why the handler
/// failed it.
async fn hand(
    kernel: &Kernel,
    component: &str,
    event: &Event,
    data: Vec<u8>,
) -> locket::Result<Result<(), String>> {
    let message = Message::received(event, data);
    kernel
        .with(component, move |accessor, instance| {
            Box::pin(async move {
                let handler = accessor.with(|mut store| {
                    let pre = instance.instance_pre(&store);
                    incoming_handler::GuestIndices::new(&pre)?.load(&mut store, instance)
                })?;
                let message = accessor.with(|mut store| store.get().table().push(message))?;
                let handled = handler.call_handle(accessor, message).await?;
                Ok(handled.map_err(|error| format!("{error:?}")))
            })
        })
        .await
}
