//! Random histories of processes that are killed, or lose the log to another one.

#![expect(clippy::unwrap_used, reason = "a test panics if it fails")]

mod support;

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    io::ErrorKind,
    mem,
    pin::pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, SystemTime},
};

use futures::{FutureExt as _, StreamExt as _, TryStreamExt as _};
use jiff::Timestamp;
use locket_core::{
    AppendError, Author, Batch, Call, Digest, Event, Input, Key, Log, Page, Position, Record,
};
use locket_log::{Error, Store};
use object_store::{ObjectStore as _, ObjectStoreExt as _, memory::InMemory, path::Path};
use rand::{RngExt as _, SeedableRng as _, rngs::SmallRng, seq::IndexedRandom as _};
use serde::{Deserialize, Serialize};
use tokio::{
    io::AsyncReadExt as _,
    join,
    runtime::Builder,
    select,
    task::{JoinSet, yield_now},
    time::{sleep, timeout},
};

use support::{Bucket, DAY, Objects};

/// With this factor, a file of a compaction ends after about 70 events.
const SIZE_FACTOR: usize = 4000;

/// A value with the position of the event that caused it.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Note(Position);

impl Record for Note {
    const TYPE: &'static str = "note@1";
}

/// A value that references a blob.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Photo(Digest);

impl Record for Photo {
    const TYPE: &'static str = "photo@1";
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
    /// Every event that was durable.
    events: BTreeMap<Position, Event>,
    /// The increments of the counter that are acknowledged, and those without an answer.
    increments: (usize, usize),
    /// The pages, with the time by the storage at which they were received.
    pages: Vec<(Vec<Key>, Option<Position>, Page, SystemTime)>,
}

type Shared = Arc<Mutex<History>>;

fn random_prefixes(rng: &mut SmallRng) -> Vec<Key> {
    let prefixes = [Key::ALL, Note::key("a"), Note::key("a/x"), Note::key("b")];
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

/// Appends batches with durable answers. A batch from outside the log host is repeated at any later
/// time if it has no answer. One of an app, which reads events that are not durable, is not.
async fn write(store: &Store, history: &Shared, objects: &Objects, mut rng: SmallRng) {
    loop {
        let is_app = rng.random_bool(0.3);
        let unanswered = if is_app { None } else { history.lock().unwrap().unanswered.pop() };
        let (author, batch) = if let Some(unanswered) = unanswered {
            unanswered
        } else {
            let hosts = ["server", "workstation"].map(|name| Author::Host(name.parse().unwrap()));
            let author = [&hosts[..], &[Author::Locket]].concat().choose(&mut rng).unwrap().clone();
            let reads = random_prefixes(&mut rng);
            let log = store.log(author.clone());
            let log = if is_app { log.ordered() } else { log };
            let page = log.read(&reads, None).await;
            let mut batch = Batch::after(page.position);
            for id in ["a/x", "a/y", "b"].sample(&mut rng, 2) {
                batch.publish(id, rng.random_bool(0.7).then_some(&Note(page.position)));
            }
            batch.call = rng.random_bool(0.5).then(|| Call {
                app: "shop".parse().unwrap(),
                configuration: page.position,
                input: Input::Event(page.position),
            });
            if rng.random_bool(0.3) {
                let photo = rng.random::<[u8; 16]>();
                let digest = store.log(author.clone()).store(&photo[..]).await.unwrap();
                batch.publish("beach", Some(&Photo(digest)));
            }
            let mut history = history.lock().unwrap();
            history.batches += 1;
            batch.publish(format!("batch/{}", history.batches), Some(&Note(page.position)));
            if rng.random_bool(0.5) {
                batch.reads.extend(reads.clone());
            }
            if !is_app {
                history.pages.push((reads, None, page, objects.now()));
            }
            (author, batch)
        };
        let log = store.log(author.clone()).with_size_factor(SIZE_FACTOR);
        let repeated = (!is_app).then(|| (author.clone(), batch.clone()));
        let mut append = Append { history, batch: repeated };
        select! {
            result = log.append(batch.clone()) => {
                append.batch = None;
                history.lock().unwrap().answers.push((author, batch, result));
            }
            () = sleep(Duration::from_millis(rng.random_range(0..300))) => {}
        }
    }
}

/// Increments a counter, like the visitors of a web app. The other events make the log large.
async fn increment(store: &Store, history: &Shared) {
    let log = store.log(Author::Host("server".parse().unwrap())).with_size_factor(SIZE_FACTOR);
    let counter = [Counter::key("")];
    loop {
        let page = log.read(&counter, None).await;
        let count = page.events.first().map_or(0, |it| it.decode::<Counter>().unwrap().unwrap().0);
        let mut batch = Batch::after(page.position);
        batch.publish("", Some(&Counter(count + 1)));
        for id in 0..4 {
            batch.publish(format!("c/{id}"), Some(&Note(page.position)));
        }
        history.lock().unwrap().increments.1 += 1;
        let result = log.append(batch).await;
        let increments = &mut history.lock().unwrap().increments;
        increments.1 -= 1;
        increments.0 += usize::from(result.is_ok());
    }
}

/// Sends web requests that only read.
async fn visit(store: &Store, mut rng: SmallRng) {
    let log = store.log(Author::Host("server".parse().unwrap()));
    loop {
        let page = log.read(&[Key::ALL], None).await;
        let mut batch = Batch::after(page.position);
        batch.reads.insert(Key::ALL);
        drop(log.append(batch).await);
        sleep(Duration::from_secs(rng.random_range(1..50))).await;
    }
}

/// Follows the log from outside its process.
async fn observe(store: &Store, history: &Shared, objects: &Objects, mut rng: SmallRng) {
    let log = store.log(Author::Locket);
    let prefixes = random_prefixes(&mut rng);
    let mut after = None;
    loop {
        let page = log.read(&prefixes, after).await;
        let position = page.position;
        history.lock().unwrap().pages.push((prefixes.clone(), after, page, objects.now()));
        after = Some(position);
    }
}

/// Handles every event below `a` once, as an app in the process of the log.
async fn handle(store: &Store) {
    let log = store.log(Author::Host("server".parse().unwrap()));
    let log = log.with_size_factor(SIZE_FACTOR).ordered();
    let handled = log.read(&[Note::key("handled")], None).await;
    let handled = handled.events.first().map(|event| event.decode::<Note>().unwrap().unwrap().0);
    let mut after = handled.unwrap_or(0.into());
    loop {
        let page = log.read(&[Note::key("a")], Some(after)).await;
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
async fn process(
    bucket: Bucket,
    opened: Arc<AtomicBool>,
    history: Shared,
    mut rng: SmallRng,
) -> Result<(), Error> {
    let objects = Arc::clone(&bucket.objects);
    let store = loop {
        match Store::open(Arc::new(bucket.clone())).await {
            Ok(store) => break store,
            Err(Error::Storage(_)) => sleep(Duration::from_secs(1)).await,
            Err(error) => return Err(error),
        }
    };
    opened.store(true, Relaxed);
    let mut fork = || SmallRng::seed_from_u64(rng.random());
    let (first, second, third, fourth, fifth) = (fork(), fork(), fork(), fork(), fork());
    let writes = rng.random_bool(0.8);
    let write = async {
        if writes {
            join!(
                write(&store, &history, &objects, first),
                write(&store, &history, &objects, second),
                write(&store, &history, &objects, third),
                increment(&store, &history),
                increment(&store, &history),
                handle(&store),
            );
        }
    };
    select! {
        _ = async { join!(write, observe(&store, &history, &objects, fourth), visit(&store, fifth)) } => {}
        _ = store.closed() => {}
    }
    let log = store.log(Author::Locket);
    let reply = timeout(Duration::from_secs(1), log.read(&[], None)).await;
    assert!(reply.is_err(), "a closed log replies");
    Ok(())
}

/// Adds every event that the storage has to the history.
async fn record(objects: &Objects, history: &Shared) {
    let bucket = Bucket::new(&Arc::new(objects.fork()), 0..1, 0);
    let store = Store::open(Arc::new(bucket)).await.unwrap();
    // The compaction of what has expired begins later.
    let log = store.log(Author::Locket).ordered();
    for event in events(&log).await {
        let mut history = history.lock().unwrap();
        // r[log.order]
        let known = history.events.entry(event.position).or_insert_with(|| event.clone());
        assert_eq!(*known, event);
    }
}

async fn events(log: &impl Log) -> Vec<Event> {
    let end = log.read(&[], None).await.position;
    let (mut events, mut after) = (Vec::new(), Position::default());
    while events.last().is_none_or(|last: &Event| last.position < end) {
        // The last positions can have no event.
        let Some(page) = log.read(&[Key::ALL], Some(after)).now_or_never() else { break };
        events.extend(page.events);
        after = page.position;
    }
    events
}

/// A process, its access to the objects, and whether it has opened the log.
type Process = (Bucket, JoinSet<Result<(), Error>>, Arc<AtomicBool>);

/// Resumes processes after another one has opened the log.
fn resume(suspended: &mut Vec<Process>) -> Vec<Process> {
    for (bucket, ..) in &*suspended {
        bucket.suspended.send_replace(false);
    }
    mem::take(suspended)
}

async fn run(seed: u64) -> Arc<Objects> {
    let mut rng = SmallRng::seed_from_u64(seed);
    // The clock of the host is up to 200 days before or after that of the storage.
    let time = SystemTime::now() - 200 * DAY + rng.random_range(0..400) * DAY;
    let objects = Arc::new(Objects::new(time));
    let history = Shared::default();
    let (mut running, mut suspended) = (Vec::new(), Vec::new());
    for _ in 0..rng.random_range(1..8) {
        // A slow process opens the log while another one writes and compacts it.
        let delay = if rng.random_bool(0.3) { 100..2000 } else { 30..80 };
        let bucket = Bucket::new(&objects, delay, rng.random());
        let mut tasks = JoinSet::new();
        let opened = Arc::<AtomicBool>::default();
        let rng_of_process = SmallRng::seed_from_u64(rng.random());
        tasks.spawn(process(bucket.clone(), opened.clone(), history.clone(), rng_of_process));
        // Several processes can open the log at the same moment.
        if rng.random_bool(0.7) {
            // One of ten processes compacts the log several times.
            let longest = if rng.random_bool(0.1) { 60_000 } else { 5000 };
            sleep(Duration::from_millis(rng.random_range(0..longest))).await;
        }
        // Each of these runs another task up to its next await.
        for _ in 0..rng.random_range(0..200) {
            yield_now().await;
        }
        let is_open = opened.load(Relaxed);
        if is_open && rng.random_bool(0.3) {
            running.append(&mut resume(&mut suspended));
        }
        match rng.random_range(0..4) {
            0 | 1 => bucket.killed.set(()).unwrap(),
            2 if is_open => {
                // Another process can delete the file before this one reads it.
                if rng.random_bool(0.5) {
                    drop(timeout(Duration::from_secs(20), bucket.exists.notified()).await);
                }
                bucket.suspended.send_replace(true);
                suspended.push((bucket, tasks, opened));
            }
            _ => running.push((bucket, tasks, opened)),
        }
        if rng.random_bool(0.5) {
            // No process runs while time passes, and every request has arrived, except those of
            // suspended processes.
            for (bucket, ..) in running.drain(..) {
                bucket.killed.set(()).unwrap();
            }
            sleep(Duration::from_secs(30)).await;
            record(&objects, &history).await;
            objects.skip(rng.random_range(20..50) * DAY);
        }
    }
    // A slow process does not open the log while another one writes. Every request has arrived before
    // the last process opens it.
    for (bucket, ..) in running.extract_if(.., |(.., opened)| !opened.load(Relaxed)) {
        bucket.killed.set(()).unwrap();
    }
    sleep(Duration::from_secs(30)).await;
    let store = Store::open(Arc::new(Bucket::new(&objects, 0..1, 0))).await.unwrap();
    running.append(&mut resume(&mut suspended));
    for (_, mut tasks, _) in running {
        // A process without the log ends within 60 s, so it answers no read from a state that is older.
        let ended = timeout(Duration::from_secs(70), tasks.join_next()).await;
        drop(ended.expect("the process ends").unwrap().unwrap());
    }
    record(&objects, &history).await;
    // r[log.retention]: what has expired is deleted within a day.
    sleep(DAY + Duration::from_secs(100)).await;

    let log = store.log(Author::Locket);
    let kept = events(&log).await;
    for event in log.read(&[Photo::key("beach")], None).await.events {
        let Photo(digest) = event.decode().unwrap().unwrap();
        assert!(log.load(digest, 0).await.is_some(), "a current event references a lost blob");
    }
    check(&kept, &history.lock().unwrap(), &objects);
    objects
}

/// Returns the time after which nothing current refers to each event. An event is kept for 30 days
/// after it.
fn ends(history: &History) -> BTreeMap<Position, Timestamp> {
    let (mut ends, mut next) = (BTreeMap::new(), BTreeMap::new());
    for (position, event) in history.events.iter().rev() {
        let superseded = next.insert(&event.key, event.time).unwrap_or(Timestamp::MAX);
        let end = if event.value.is_some() { superseded } else { event.time };
        ends.insert(*position, end);
    }
    let mut named = ends.clone();
    for (position, event) in &history.events {
        if let Author::App(Call { configuration, input: Input::Event(input), .. }, _) =
            &event.author
        {
            for name in [configuration, input] {
                named.entry(*name).and_modify(|end| *end = ends[position].max(*end));
            }
        }
    }
    // A removal is kept while an older event of its key is.
    let mut older = BTreeMap::new();
    for (position, event) in &history.events {
        let end = named.get_mut(position).unwrap();
        let older = older.entry(&event.key).or_insert(*end);
        if event.value.is_none() {
            *end = (*older).max(*end);
        }
        *older = (*older).max(*end);
    }
    named
}

/// Compares the answers, the pages and the events that are kept with all events.
fn check(kept: &[Event], history: &History, objects: &Objects) {
    let end = *history.events.last_key_value().map_or(&Position::default(), |(last, _)| last);
    // r[log.retention]
    let positions = kept.iter().map(|event| event.position).collect::<BTreeSet<_>>();
    let ends = ends(history);
    let has_expired = |position: &Position, time: SystemTime| {
        ends[position] <= Timestamp::try_from(time - 30 * DAY).unwrap()
    };
    let (now, last_day) = (objects.now(), objects.now() - DAY - Duration::from_secs(100));
    for event in kept {
        assert_eq!(history.events[&event.position], *event);
        assert!(!has_expired(&event.position, last_day), "{event:?} has expired and is kept");
    }
    for (position, event) in &history.events {
        let is_kept = positions.contains(position) || has_expired(position, now);
        assert!(is_kept, "{event:?} is lost");
    }

    // r[log.order]
    for (prefixes, after, page, time) in &history.pages {
        assert!(
            page.events.last().is_none_or(|it| it.position <= end),
            "the log has lost {page:?}"
        );
        let start = after.unwrap_or_default();
        let selected = history.events.values().filter(|event| {
            event.position > start
                && event.position <= page.position
                && prefixes.iter().any(|prefix| event.key.starts_with(prefix))
        });
        if after.is_some() {
            let mut events = page.events.iter().peekable();
            for event in selected {
                if events.next_if_eq(&event).is_none() {
                    assert!(
                        has_expired(&event.position, *time),
                        "the page {after:?}..{} at {time:?} misses {event:?}",
                        page.position,
                    );
                }
            }
            assert_eq!(events.next(), None);
        } else {
            let current: BTreeMap<_, _> = selected.map(|event| (&event.key, event)).collect();
            let mut current: Vec<_> = current.into_values().collect();
            current.retain(|event| event.value.is_some());
            current.sort_by_key(|event| event.position);
            assert_eq!(page.events.iter().collect::<Vec<_>>(), current, "at {}", page.position);
        }
    }

    // r[log.conflict]
    let conflicts = |batch: &Batch, event: &Event| {
        event.position > batch.after
            && (batch.events.contains_key(&event.key)
                || batch.reads.iter().any(|prefix| event.key.starts_with(prefix)))
    };
    let compacted = objects.compacted.lock().unwrap();
    let is_id = |(_, (key, _)): &(u64, (&Key, _))| key.starts_with(&Note::key("batch"));
    for (author, batch, result) in &history.answers {
        let author = match (author, &batch.call) {
            (Author::Host(host), Some(call)) => Author::App(call.clone(), host.clone()),
            (author, _) => author.clone(),
        };
        match result {
            Ok(last) => {
                // The answer to a repeated batch is the position of its last event that is kept.
                let (index, (id, _)) = (0..).zip(&batch.events).find(is_id).unwrap();
                let id = history.events.values().find(|event| event.key == *id).unwrap();
                let first = u64::from(id.position) - index;
                let end = Position::from(first + batch.events.len() as u64);
                assert!((Position::from(first)..end).contains(last));
                let appended = history.events.range(Position::from(first)..end);
                let appended: Vec<_> = appended.map(|(_, event)| event).collect();
                assert!(appended.iter().map(|it| (&it.key, &it.value)).eq(&batch.events));
                assert!(appended.iter().all(|event| event.author == author));
                let mut before = history.events.range(..Position::from(first));
                assert!(!before.any(|(_, event)| conflicts(batch, event)));
            }
            Err(AppendError::Conflict) => {
                let is_conflict = history.events.values().any(|event| conflicts(batch, event));
                assert!(is_conflict || compacted.range(u64::from(batch.after) + 1..).count() > 0);
            }
            Err(error) => panic!("{error}"),
        }
    }
    let batches = Note::key("batch");
    let batches =
        history.events.values().map(|event| &event.key).filter(|it| it.starts_with(&batches));
    let count = batches.clone().count();
    assert_eq!(batches.collect::<BTreeSet<_>>().len(), count, "a batch is in the log once");

    // r[log.conflict]: every acknowledged increment is counted.
    let counter = history.events.values().rfind(|event| event.key == Counter::key(""));
    let count = counter.map_or(0, |event| event.decode::<Counter>().unwrap().unwrap().0);
    let (acknowledged, unanswered) = history.increments;
    let expected = acknowledged..=acknowledged + unanswered;
    assert!(expected.contains(&count), "{count} increments are counted of {expected:?}");

    // r[log.durable]: the app has handled each event once and in order, unless it had expired, and no
    // event has lost its cause.
    let handled = history.events.values().filter(|event| event.key == Note::key("handled"));
    let mut handled = handled.map(|it| it.decode::<Note>().unwrap().unwrap().0).peekable();
    for event in history.events.values().filter(|event| event.key.starts_with(&Note::key("a"))) {
        if handled.next_if_eq(&event.position).is_none() && handled.peek().is_some() {
            assert!(has_expired(&event.position, now), "{event:?} is not handled");
        }
    }
    assert_eq!(handled.next(), None);
}

#[tokio::test(start_paused = true)]
async fn a_log_is_taken_over_while_it_is_written() {
    // The log has more than 400 files then, which can't be read between two writes.
    for seed in 0..20 {
        let objects = Arc::new(Objects::default());
        let open = async |seed| {
            let bucket = Bucket { has_faults: false, ..Bucket::new(&objects, 30..80, seed) };
            Store::open(Arc::new(bucket)).await.unwrap()
        };
        let old = open(seed).await;
        let log = old.log(Author::Locket);
        let append = async {
            loop {
                let mut batch = Batch::after(log.read(&[], None).await.position);
                batch.publish("", Some(&Counter(0)));
                log.append(batch).await.unwrap();
            }
        };
        select! {
            () = append => {}
            new = timeout(Duration::from_secs(130), sleep(Duration::from_secs(100)).then(|()| open(!seed))) => {
                drop(new.expect("the other process always creates the next file first"));
            }
        }
    }
}

// r[log.durable]
#[tokio::test(start_paused = true)]
async fn a_log_is_opened_while_it_is_compacted() {
    let objects = Arc::new(Objects::default());
    let store = Store::open(Arc::new(Bucket::new(&objects, 0..1, 0))).await.unwrap();
    let log = store.log(Author::Locket);
    let publish = async |id: &str, value: Option<&Note>| {
        let mut batch = Batch::after(log.read(&[], None).await.position);
        batch.publish(id, value);
        log.append(batch).await.unwrap()
    };
    publish("a", None).await;

    // The compaction begins up to 60 s after 31 days. The other process reads the files before, and
    // creates the next one after it. The compaction has stored and deleted a file with this name.
    sleep(30 * DAY + Duration::from_mins(24 * 60 - 1)).await;
    let slow = Bucket { has_faults: false, ..Bucket::new(&objects, 100_000..100_001, 0) };
    let (second, position) = join!(Store::open(Arc::new(slow)), async {
        sleep(Duration::from_secs(125)).await;
        publish("b", Some(&Note(0.into()))).await
    });
    let events = second.unwrap().log(Author::Locket).ordered().read(&[Key::ALL], None).await.events;
    assert_eq!(events.iter().map(|event| event.position).collect::<Vec<_>>(), [position]);
}

#[tokio::test]
async fn a_log_that_cannot_be_read_is_not_changed() {
    let storage = Arc::new(InMemory::new());
    let path = Path::from(format!("log/{:020}", 1));
    let reason = async || Store::open(storage.clone()).await.unwrap_err().to_string();
    for (contents, expected) in [
        (&b"damaged"[..], "it is too short"),
        (b"locket\x02\x01\0\0\0\0\0\0\0\0", "it has the unknown format `locket\\x02\\x01`"),
        (b"locket\x01\x01\0\0\0\0\0\0\0\0", "its checksum is wrong"),
    ] {
        storage.put(&path, contents.to_vec().into()).await.unwrap();
        let expected = format!("the storage is not accessible: `{path}`: {expected}");
        assert_eq!(reason().await, expected);
        assert_eq!(storage.list(None).count().await, 1);
    }

    // Three processes, of which each creates a file.
    storage.delete(&path).await.unwrap();
    for _ in 0..3 {
        Store::open(storage.clone()).await.unwrap();
    }
    storage.delete(&format!("log/{:020}", 2).into()).await.unwrap();
    assert_eq!(reason().await, "the storage has no file with the position 2");
}

#[tokio::test(start_paused = true)]
async fn a_blob_that_ends_early_is_not_damaged() {
    let bucket = Bucket::new(&Arc::default(), 0..1, 0);
    let log = Store::open(Arc::new(bucket.clone())).await.unwrap().log(Author::Locket);
    let digest = log.store(&b"photo"[..]).await.unwrap();
    bucket.is_cut.store(true, Relaxed);
    for offset in [0, 2] {
        let blob = log.load(digest, offset).await.unwrap();
        let error = pin!(blob).read_to_end(&mut Vec::new()).await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnexpectedEof);
    }
}

/// An app that appends without end waits while the storage fails.
#[tokio::test(start_paused = true)]
async fn an_append_waits_while_many_events_are_not_durable() {
    #[derive(Serialize, Deserialize)]
    struct Text(String);

    impl Record for Text {
        const TYPE: &'static str = "text@1";
    }

    let objects = Arc::new(Objects::default());
    let bucket = Bucket::new(&objects, 0..1, 0);
    let store = Store::open(Arc::new(bucket.clone())).await.unwrap();
    let log = store.log(Author::Locket).ordered();
    let append = async || {
        let mut batch = Batch::after(log.read(&[], None).await.position);
        batch.publish("", Some(&Text("x".repeat(1 << 20))));
        timeout(Duration::from_mins(10), log.append(batch)).await
    };

    bucket.is_down.store(true, Relaxed);
    let mut appended = 0;
    while append().await.is_ok() {
        appended += 1;
        assert!(appended < 100, "the events fill the memory");
    }
    assert_eq!(appended, 16);

    bucket.is_down.store(false, Relaxed);
    for _ in 0..200 {
        // A compaction can run while an append waits.
        while append().await.unwrap() == Err(AppendError::Conflict) {}
    }
}

/// Makes a directory of the copy equal to that of the storage, in the way of `rclone sync`: it lists
/// the files, copies those that are missing, and begins again if one of them has been deleted. Then
/// it deletes the others. Returns how often it has begun again.
async fn sync(storage: &Bucket, copy: &Bucket, directory: &str) -> usize {
    let list = async |bucket: &Bucket| -> BTreeSet<Path> {
        let files = bucket.list(Some(&Path::from(directory)));
        files.map_ok(|file| file.location).try_collect().await.unwrap()
    };
    let mut repeated = 0;
    let files = 'list: loop {
        let files = list(storage).await;
        for file in files.difference(&list(copy).await) {
            match storage.get(file).await {
                Err(object_store::Error::NotFound { .. }) => {
                    repeated += 1;
                    continue 'list;
                }
                contents => {
                    let contents = contents.unwrap().bytes().await.unwrap();
                    copy.put(file, contents.into()).await.unwrap();
                }
            }
        }
        break files;
    };
    for file in list(copy).await.difference(&files) {
        copy.delete(file).await.unwrap();
    }
    repeated
}

/// Sets one of 50 keys to a blob, again and again.
async fn photograph(log: &impl Log, mut rng: SmallRng) {
    loop {
        let digest = log.store(&rng.random::<[u8; 16]>()[..]).await.unwrap();
        let mut batch = Batch::after(log.read(&[], None).await.position);
        batch.publish(rng.random_range(0..50), Some(&Photo(digest)));
        log.append(batch).await.unwrap();
        sleep(Duration::from_millis(rng.random_range(0..500))).await;
    }
}

// r[mirror.order]
#[tokio::test(start_paused = true)]
async fn a_copy_has_every_event_before_it_and_their_blobs() {
    let first = number("LOG_SEED").unwrap_or_else(rand::random);
    let mut repeated = 0;
    for seed in (0..10).map(|run| first.wrapping_add(run)) {
        println!("LOG_SEED={seed}");
        let mut rng = SmallRng::seed_from_u64(seed);
        let bucket =
            |objects, seed| Bucket { has_faults: false, ..Bucket::new(objects, 5..50, seed) };
        let (objects, copied) = (Arc::new(Objects::default()), Arc::new(Objects::default()));
        let copy = bucket(&copied, seed);
        for _ in 0..10 {
            let storage = bucket(&objects, rng.random());
            let store = Store::open(Arc::new(storage.clone())).await.unwrap();
            let log = store.log(Author::Locket).with_size_factor(SIZE_FACTOR);
            let (pause, writer) = (rng.random_range(0..60), rng.random());
            let mirror = async {
                // The first compaction begins within a minute.
                sleep(Duration::from_secs(pause)).await;
                let before = log.read(&[Key::ALL], None).await;
                repeated += sync(&storage, &copy, "log").await;
                repeated += sync(&storage, &copy, "blob").await;
                before.events
            };
            let before = select! {
                () = photograph(&log, SmallRng::seed_from_u64(writer)) => continue,
                before = mirror => before,
            };
            // Events and blobs expire while no process runs.
            storage.killed.set(()).unwrap();
            sleep(Duration::from_secs(1)).await;
            objects.skip(11 * DAY);

            let bucket = Bucket::new(&Arc::new(copied.fork()), 0..1, 0);
            let opened = Store::open(Arc::new(bucket.clone())).await.unwrap().log(Author::Locket);
            let after = opened.read(&[Key::ALL], None).await.events;
            let after: BTreeMap<_, _> = after.iter().map(|it| (&it.key, it)).collect();
            for event in &before {
                let copied = after[&event.key];
                assert!(copied == event || copied.position > event.position);
            }
            for event in after.values() {
                let Photo(digest) = event.decode().unwrap().unwrap();
                assert!(opened.load(digest, 0).await.is_some(), "{event:?} has no blob");
            }
            bucket.killed.set(()).unwrap();
        }
    }
    assert!(repeated > 0, "no file was deleted while it was copied");
}

/// Returns a number in the environment.
fn number(name: &str) -> Option<u64> {
    env::var(name).ok().map(|text| text.parse().unwrap())
}

/// Runs `LOG_RUNS` histories, the first of which has the seed `LOG_SEED`.
#[test]
fn no_observed_event_is_lost() {
    let first = number("LOG_SEED").unwrap_or_else(rand::random);
    let (runs, mut late, mut parts) = (number("LOG_RUNS").unwrap_or(20), [0; 4], 0);
    for seed in (0..runs).map(|run| first.wrapping_add(run)) {
        println!("LOG_SEED={seed}");
        let mut runtime = Builder::new_current_thread();
        runtime.enable_all().start_paused(true).event_interval(1);
        let objects = runtime.build().unwrap().block_on(run(seed));
        for (sum, late) in late.iter_mut().zip(&objects.late) {
            *sum += late.load(Relaxed);
        }
        let names = objects.compacted.lock().unwrap();
        parts += names.iter().filter(|name| names.contains(&(*name + 1))).count();
    }
    println!("late writes, files of compactions, deletions of files and of blobs: {late:?}");
    println!("files of compactions before the last one: {parts}");
    // One of ten histories has a late deletion of a blob.
    assert!(runs < 500 || parts > 0 && late.iter().all(|count| *count > 0));
}
