//! Random histories of processes that are killed, or lose the log to another one.

#![expect(clippy::unwrap_used, reason = "a test panics if it fails")]

mod support;

use std::{
    collections::BTreeMap,
    env,
    sync::{Arc, Mutex},
    time::Duration,
};

use locket_core::{
    AppendError, Author, Batch, Call, Event, Input, Key, Log, Page, Position, Record,
};
use locket_log::{Error, Store};
use object_store::{ObjectStoreExt as _, memory::InMemory};
use rand::{RngExt as _, SeedableRng as _, rngs::SmallRng, seq::IndexedRandom as _};
use serde::{Deserialize, Serialize};
use tokio::{
    join,
    runtime::Builder,
    select,
    task::{JoinSet, yield_now},
    time::{sleep, timeout},
};

use support::Bucket;

/// A value with the position of the event that caused it.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Note(Position);

impl Record for Note {
    const TYPE: &'static str = "note@1";
}

/// The number of increments.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Counter(usize);

impl Record for Counter {
    const TYPE: &'static str = "counter@1";
}

/// What the callers outside the log host know.
#[derive(Default)]
struct History {
    /// The number of batches.
    batches: u32,
    /// The batches whose append was dropped without an answer.
    unanswered: Vec<(Author, Batch)>,
    answers: Vec<(Author, Batch, Result<Position, AppendError>)>,
    /// The increments of the counter that are acknowledged, and those without an answer.
    increments: (usize, usize),
    pages: Vec<(Vec<Key>, Option<Position>, Page)>,
}

type Shared = Arc<Mutex<History>>;

fn random_prefixes(rng: &mut SmallRng) -> Vec<Key> {
    let prefixes = [Key::ALL, Key::of::<Note>("a"), Key::of::<Note>("a/x"), Key::of::<Note>("b")];
    prefixes.sample(rng, 2).cloned().collect()
}

/// An append, which the history contains if it is dropped without an answer.
struct Append<'a> {
    history: &'a Shared,
    batch: Option<(Author, Batch)>,
}

impl Drop for Append<'_> {
    fn drop(&mut self) {
        self.history.lock().unwrap().unanswered.extend(self.batch.take());
    }
}

/// Appends batches with durable answers, and repeats those without an answer.
async fn write(store: &Store, history: &Shared, mut rng: SmallRng) {
    loop {
        let unanswered = history.lock().unwrap().unanswered.pop();
        let (author, batch) = if let Some(unanswered) = unanswered {
            unanswered
        } else {
            let hosts = ["server", "workstation"].map(|name| Author::Host(name.parse().unwrap()));
            let author = [&hosts[..], &[Author::Locket]].concat().choose(&mut rng).unwrap().clone();
            let reads = random_prefixes(&mut rng);
            let page = store.durable(author.clone()).read(&reads, None).await;
            let mut batch = Batch::after(page.position);
            for id in ["a/x", "a/y", "b"].sample(&mut rng, 2) {
                batch.publish(id, rng.random_bool(0.7).then_some(&Note(page.position)));
            }
            batch.call = rng.random_bool(0.5).then(|| Call {
                app: "shop".parse().unwrap(),
                configuration: page.position,
                input: Input::Event(page.position),
            });
            let mut history = history.lock().unwrap();
            history.batches += 1;
            batch.publish(format!("batch/{}", history.batches), Some(&Note(page.position)));
            if rng.random_bool(0.5) {
                batch.reads.extend(reads.clone());
            }
            history.pages.push((reads, None, page));
            (author, batch)
        };
        let log = store.durable(author.clone());
        let mut append = Append { history, batch: Some((author, batch.clone())) };
        select! {
            result = log.append(batch) => {
                let (author, batch) = append.batch.take().unwrap();
                history.lock().unwrap().answers.push((author, batch, result));
            }
            () = sleep(Duration::from_millis(rng.random_range(0..300))) => {}
        }
    }
}

/// Increments a counter, like the visitors of a web app.
async fn increment(store: &Store, history: &Shared) {
    let log = store.durable(Author::Host("server".parse().unwrap()));
    let counter = [Key::of::<Counter>("")];
    loop {
        let page = log.read(&counter, None).await;
        let count = page.events.first().map_or(0, |it| it.decode::<Counter>().unwrap().unwrap().0);
        let mut batch = Batch::after(page.position);
        batch.publish("", Some(&Counter(count + 1)));
        history.lock().unwrap().increments.1 += 1;
        let result = log.append(batch).await;
        let increments = &mut history.lock().unwrap().increments;
        increments.1 -= 1;
        increments.0 += usize::from(result.is_ok());
    }
}

/// Follows the log from outside its process.
async fn observe(store: &Store, history: &Shared, mut rng: SmallRng) {
    let log = store.durable(Author::Locket);
    let prefixes = random_prefixes(&mut rng);
    let mut after = None;
    loop {
        let page = log.read(&prefixes, after).await;
        let position = page.position;
        history.lock().unwrap().pages.push((prefixes.clone(), after, page));
        after = Some(position);
    }
}

/// Handles every event below `a` once, as an app in the process of the log.
async fn handle(store: &Store) {
    let log = store.ordered(Author::Host("server".parse().unwrap()));
    let handled = log.read(&[Key::of::<Note>("handled")], None).await;
    let handled = handled.events.first().map(|event| event.decode::<Note>().unwrap().unwrap().0);
    let mut after = handled.unwrap_or(0.into());
    loop {
        let page = log.read(&[Key::of::<Note>("a")], Some(after)).await;
        after = page.position;
        let mut position = page.position;
        for event in page.events {
            let mut batch = Batch::after(position);
            batch.publish("handled", Some(&Note(event.position)));
            position = log.append(batch).await.unwrap();
        }
    }
}

/// Serves the log until another process takes it over.
async fn process(bucket: Bucket, history: Shared, mut rng: SmallRng) -> Result<(), Error> {
    let store = loop {
        match Store::open(Arc::new(bucket.clone())).await {
            Ok(store) => break store,
            Err(Error::Storage(_)) => sleep(Duration::from_secs(1)).await,
            Err(error) => return Err(error),
        }
    };
    let mut fork = || SmallRng::seed_from_u64(rng.random());
    let (first, second, third, fourth) = (fork(), fork(), fork(), fork());
    select! {
        _ = async { join!(
            write(&store, &history, first),
            write(&store, &history, second),
            write(&store, &history, third),
            increment(&store, &history),
            increment(&store, &history),
            observe(&store, &history, fourth),
            handle(&store),
        ) } => {}
        _ = store.closed() => {}
    }
    Ok(())
}

async fn run(seed: u64) {
    let mut rng = SmallRng::seed_from_u64(seed);
    let objects = Arc::new(InMemory::new());
    // An empty snapshot. The next one is written after file 1000.
    let snapshot = format!("snapshot/{:020}", 980 + rng.random_range(0..20));
    objects.put(&snapshot.into(), vec![0; 3].into()).await.unwrap();
    let history = Shared::default();
    let mut replaced = Vec::new();
    for _ in 0..rng.random_range(1..6) {
        let bucket = Bucket::new(&objects, 30..80, rng.random());
        let mut tasks = JoinSet::new();
        let process =
            process(bucket.clone(), history.clone(), SmallRng::seed_from_u64(rng.random()));
        tasks.spawn(process);
        sleep(Duration::from_millis(rng.random_range(0..3000))).await;
        // Each of these runs another task up to its next await.
        for _ in 0..rng.random_range(0..200) {
            yield_now().await;
        }
        if rng.random_bool(0.6) {
            bucket.killed.set(()).unwrap();
        } else {
            replaced.push(tasks);
        }
    }
    // The processes that are still opening the log do so before the last one.
    sleep(Duration::from_secs(60)).await;
    let store = Store::open(Arc::new(Bucket::new(&objects, 0..1, 0))).await.unwrap();
    for mut tasks in replaced {
        // r[log.order]: a process without the log ends.
        let ended = timeout(Duration::from_secs(600), tasks.join_next()).await;
        drop(ended.expect("the process ends").unwrap().unwrap());
    }

    let log = store.durable(Author::Locket);
    let end = log.read(&[], None).await.position;
    let mut events = Vec::new();
    let mut after = Position::from(0);
    while after < end {
        let page = log.read(&[Key::ALL], Some(after)).await;
        events.extend(page.events);
        after = page.position;
    }
    check(&events, end, &history.lock().unwrap());
}

/// Compares the answers and the pages with the events that the log has at the end.
fn check(events: &[Event], end: Position, history: &History) {
    // r[log.order]
    assert!(events.is_sorted_by(|a, b| a.position < b.position));
    for (prefixes, after, page) in &history.pages {
        assert!(page.position <= end, "the log has lost {:?}", page.events.last());
        let start = after.unwrap_or(0.into());
        let selected = events.iter().filter(|event| {
            event.position > start
                && event.position <= page.position
                && prefixes.iter().any(|prefix| event.key.starts_with(prefix))
        });
        let expected: Vec<_> = if after.is_some() {
            selected.collect()
        } else {
            let current: BTreeMap<_, _> = selected.map(|event| (&event.key, event)).collect();
            let mut current: Vec<_> = current.into_values().collect();
            current.retain(|event| event.value.is_some());
            current.sort_by_key(|event| event.position);
            current
        };
        assert!(page.events.iter().eq(expected));
    }

    // r[log.conflict]
    let conflicts = |batch: &Batch, event: &Event| {
        event.position > batch.after
            && (batch.events.contains_key(&event.key)
                || batch.reads.iter().any(|prefix| event.key.starts_with(prefix)))
    };
    for (author, batch, result) in &history.answers {
        let author = match (author, &batch.call) {
            (Author::Host(host), Some(call)) => Author::App(call.clone(), host.clone()),
            (author, _) => author.clone(),
        };
        match result {
            Ok(position) => {
                let last = events.iter().position(|event| event.position == *position);
                let (before, appended) = events[..=last.expect("the batch is in the log")]
                    .split_at(last.unwrap() + 1 - batch.events.len());
                assert!(appended.iter().map(|it| (&it.key, &it.value)).eq(&batch.events));
                assert!(appended.iter().all(|event| event.author == author));
                assert!(!before.iter().any(|event| conflicts(batch, event)));
            }
            Err(AppendError::Conflict(key)) => {
                assert!(events.iter().any(|event| event.key == *key && conflicts(batch, event)));
            }
            Err(error) => panic!("{error}"),
        }
    }
    let batches = Key::of::<Note>("batch");
    let mut batches: Vec<_> = events.iter().filter(|it| it.key.starts_with(&batches)).collect();
    batches.sort_by_key(|event| &event.key);
    assert!(batches.is_sorted_by(|a, b| a.key < b.key), "a batch is in the log once");

    // r[log.conflict]: every acknowledged increment is counted.
    let counter = events.iter().rfind(|event| event.key == Key::of::<Counter>(""));
    let count = counter.map_or(0, |event| event.decode::<Counter>().unwrap().unwrap().0);
    let (acknowledged, unanswered) = history.increments;
    let expected = acknowledged..=acknowledged + unanswered;
    assert!(expected.contains(&count), "{count} increments are counted of {expected:?}");

    // r[log.durable]: the app has handled each event once, and no event has lost its cause.
    let handled = events.iter().filter(|event| event.key == Key::of::<Note>("handled"));
    let handled = handled.map(|event| event.decode::<Note>().unwrap().unwrap().0);
    let caused = events.iter().filter(|event| event.key.starts_with(&Key::of::<Note>("a")));
    let caused: Vec<_> = caused.map(|event| event.position).collect();
    assert!(caused.starts_with(&handled.collect::<Vec<_>>()));
}

/// Runs `LOG_RUNS` histories, the first of which has the seed `LOG_SEED`.
#[test]
fn no_observed_event_is_lost() {
    let number = |name| env::var(name).ok().map(|text| text.parse().unwrap());
    let first: u64 = number("LOG_SEED").unwrap_or_else(rand::random);
    for seed in (0..number("LOG_RUNS").unwrap_or(50)).map(|run| first.wrapping_add(run)) {
        println!("LOG_SEED={seed}");
        let mut runtime = Builder::new_current_thread();
        runtime.enable_all().start_paused(true).event_interval(1);
        runtime.build().unwrap().block_on(run(seed));
    }
}
