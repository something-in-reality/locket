//! The log in process: a server on one iroh endpoint over fjall in a temporary directory, and its
//! clients on others, every endpoint on loopback with relays disabled.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::FutureExt as _;
use identity::{EndpointId, Format, Id, SecretKey};
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, RelayMode};
use log::server::Server;
use log::{Error, Log, Offset, Payload, Record};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

/// A test topic's payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Note(String);

impl Format for Note {
    const NAME: &'static str = "a note";
}

impl Payload for Note {
    const TOPIC: &'static str = "note";
}

/// A note of the format version after [`Note`]'s, on [`Note`]'s topic: a text and a count.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Newer(String, u32);

impl Format for Newer {
    const NAME: &'static str = "a newer note";
    const VERSION: u32 = 2;
}

impl Payload for Newer {
    const TOPIC: &'static str = Note::TOPIC;
}

/// A payload on [`Note`]'s topic at [`Note`]'s version whose bytes fail to decode as a `Note`:
/// what a writer whose format changed without its version appends.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Undecodable(u64);

impl Format for Undecodable {
    const NAME: &'static str = "an undecodable note";
}

impl Payload for Undecodable {
    const TOPIC: &'static str = Note::TOPIC;
}

/// A payload of a topic nobody writes until the test authorizes it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Unwritten;

impl Format for Unwritten {
    const NAME: &'static str = "an unwritten record";
}

impl Payload for Unwritten {
    const TOPIC: &'static str = "unwritten";
}

/// Returns the key of `seed`.
fn key(seed: u8) -> SecretKey {
    SecretKey::from_bytes(&[seed; 32])
}

/// Returns the id of the log whose endpoint binds the key of `seed`, read as a membership holds it.
fn log_host(seed: u8) -> Id<identity::Log> {
    key(seed).public().to_string().parse().expect("an id")
}

/// Binds an endpoint under `key` on loopback alone, with relays disabled, finding others through
/// `lookup`.
async fn endpoint(key: SecretKey, lookup: &MemoryLookup) -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .expect("a loopback address")
        .address_lookup(lookup.clone())
        .bind()
        .await
        .expect("an endpoint")
}

/// Serves a log over the store in `dir` on an endpoint under `key`, which `lookup` finds, and
/// returns the router and the server.
async fn serve(
    key: SecretKey,
    lookup: &MemoryLookup,
    dir: &std::path::Path,
    writes: impl Fn(&EndpointId, &str) -> bool + Send + Sync + 'static,
) -> (Router, Server) {
    let host = endpoint(key, lookup).await;
    lookup.add_endpoint_info(host.addr());
    let server = Server::open(dir, writes).expect("the store");
    let router = Router::builder(host)
        .accept(log::ALPN, server.clone())
        .spawn();
    (router, server)
}

/// The longest a test waits for a fold to reach a state.
const WAIT: Duration = Duration::from_secs(30);

/// Returns the state of `fold` once `reached` accepts it; panics naming `what` if the fold ends
/// first or [`WAIT`] passes.
async fn reached<S: Clone>(
    fold: &mut watch::Receiver<S>,
    what: &str,
    reached: impl FnMut(&S) -> bool,
) -> S {
    tokio::time::timeout(WAIT, fold.wait_for(reached))
        .await
        .unwrap_or_else(|_| panic!("{what} within {WAIT:?}"))
        .unwrap_or_else(|_| panic!("the fold ends before {what}"))
        .clone()
}

/// Returns the notes' texts.
fn texts(notes: &[Record<Note>]) -> Vec<&str> {
    notes.iter().map(|note| note.payload.0.as_str()).collect()
}

// A writer appends; a fold resolves once it has folded the history, skipping a record of a newer
// version, and follows each live record; a fold of the log after a record folds the records
// after it; an append dropped once its payload is sent leaves the next append's answer its own,
// the dropped payload stored or not, before or after it; and the log's own host writes in
// process, as its own endpoint.
#[tokio::test]
async fn fold_resolves_after_the_history_and_follows_appends() {
    let (writer, reader) = (key(2), key(3));
    let writer_id = writer.public();
    let lookup = MemoryLookup::new();
    let store = tempfile::tempdir().expect("a directory");
    let host_id = key(1).public();
    let (router, server) = serve(key(1), &lookup, store.path(), move |author, _| {
        [writer_id, host_id].contains(author)
    })
    .await;

    let appending = Log::new(endpoint(writer, &lookup).await, log_host(1));
    let mut notes = appending.writer::<Note>();
    let mut newer = appending.writer::<Newer>();
    let one = notes.append(&Note("one".into())).await.expect("an append");
    newer
        .append(&Newer("from a newer build".into(), 1))
        .await
        .expect("an append");
    let two = notes.append(&Note("two".into())).await.expect("an append");
    assert!(one < two, "{one} then {two}");

    let reading = Log::new(endpoint(reader, &lookup).await, log_host(1));
    let mut folded = reading
        .fold(Vec::<Record<Note>>::push)
        .await
        .expect("the fold");
    assert_eq!(texts(&folded.borrow()), ["one", "two"]);
    newer
        .append(&Newer("live, from a newer build".into(), 1))
        .await
        .expect("an append");
    let three = notes
        .append(&Note("three".into()))
        .await
        .expect("an append");
    let live = reached(&mut folded, "a live record", |notes| notes.len() == 3).await;
    assert_eq!(texts(&live), ["one", "two", "three"]);
    assert_eq!(
        live.iter().map(|note| note.offset).collect::<Vec<_>>(),
        [one, two, three]
    );
    assert!(live.iter().all(|note| note.author == writer_id));
    assert!(live.is_sorted_by_key(|note| note.time));

    let dropped = notes.append(&Note("dropped".into())).now_or_never();
    assert!(
        dropped.is_none(),
        "an append answered within its first poll: {dropped:?}"
    );
    let four = notes.append(&Note("four".into())).await.expect("an append");
    let stored = reached(&mut folded, "the fourth note", |notes| {
        notes.iter().any(|note| note.offset == four)
    })
    .await;
    let fourth = stored.iter().find(|note| note.offset == four);
    assert_eq!(fourth.map(|note| &note.payload.0[..]), Some("four"));

    let later = reading.after(two).fold(Vec::<Record<Note>>::push).await;
    let later = later.expect("the fold").borrow().clone();
    let last = later.last().expect("a record after the second").offset;
    let stored = reached(&mut folded, "the later fold's records", |notes| {
        notes.iter().any(|note| note.offset == last)
    })
    .await;
    let after: Vec<_> = stored
        .into_iter()
        .filter(|note| two < note.offset && note.offset <= last)
        .collect();
    assert_eq!(texts(&later), texts(&after));
    assert_eq!(later.first().map(|note| note.offset), Some(three));

    let local = server
        .client(router.endpoint())
        .writer::<Note>()
        .append(&Note("local".into()))
        .await
        .expect("an append in process");
    let stored = reached(&mut folded, "the local note", |notes| {
        notes.iter().any(|note| note.offset == local)
    })
    .await;
    let note = stored.iter().find(|note| note.offset == local);
    assert_eq!(
        note.map(|note| (note.author, &note.payload.0[..])),
        Some((host_id, "local"))
    );

    router.shutdown().await.expect("the router stops");
}

// Two writers plan against the same newest record: the first conditional append is stored, the
// second is refused naming the record that moved the topic, and stores nothing; a writer that
// names the new newest record is stored, and so is its next append, which expects its own. A
// conditional append to an empty topic expects none, and an unconditional writer appends past
// every condition.
#[tokio::test(flavor = "multi_thread")]
async fn a_stale_conditional_append_is_refused() {
    let lookup = MemoryLookup::new();
    let store = tempfile::tempdir().expect("a directory");
    let (router, _server) = serve(key(1), &lookup, store.path(), |_, _| true).await;
    let (one, two) = (
        Log::new(endpoint(key(2), &lookup).await, log_host(1)),
        Log::new(endpoint(key(3), &lookup).await, log_host(1)),
    );

    let first = one
        .writer::<Note>()
        .after(None)
        .append(&Note("first".into()))
        .await
        .expect("an append to an empty topic");
    let refused = two
        .writer::<Note>()
        .after(None)
        .append(&Note("also first".into()))
        .await
        .expect_err("a stale append");
    assert!(
        matches!(refused, Error::Conflict { expected: None, found } if found == first),
        "{refused}"
    );

    let mut planned = one.writer::<Note>().after(Some(first));
    let mut stale = two.writer::<Note>().after(Some(first));
    let second = planned
        .append(&Note("second".into()))
        .await
        .expect("a fresh append");
    let refused = stale
        .append(&Note("from a stale plan".into()))
        .await
        .expect_err("a stale append");
    assert_eq!(
        refused.to_string(),
        format!("mismatched newest record: expected offset {first}, found offset {second}")
    );
    let third = planned
        .append(&Note("third".into()))
        .await
        .expect("the writer expects its own append");
    let fourth = two
        .writer::<Note>()
        .append(&Note("unconditional".into()))
        .await
        .expect("an unconditional append");
    let fifth = two
        .writer::<Note>()
        .after(Some(fourth))
        .append(&Note("fresh again".into()))
        .await
        .expect("a fresh append");
    assert!(first < second && second < third && third < fourth && fourth < fifth);

    let notes = two.fold(Vec::<Record<Note>>::push).await.expect("the fold");
    assert_eq!(
        texts(&notes.borrow()),
        ["first", "second", "third", "unconditional", "fresh again"]
    );
    router.shutdown().await.expect("the router stops");
}

// An append is refused while the log's function says no, and accepted on the same writer the
// moment it says yes; neither a read nor a refused append creates storage, and the first stored
// append creates the topic's keyspace, which a waiting fold then holds.
#[tokio::test(flavor = "multi_thread")]
async fn append_is_authorized_as_it_arrives() {
    let lookup = MemoryLookup::new();
    let store = tempfile::tempdir().expect("a directory");
    let allowed = Arc::new(AtomicBool::new(false));
    let writes = {
        let allowed = Arc::clone(&allowed);
        move |_: &EndpointId, topic: &str| {
            topic == Unwritten::TOPIC && allowed.load(Ordering::SeqCst)
        }
    };
    let (router, _server) = serve(key(1), &lookup, store.path(), writes).await;
    let log = Log::new(endpoint(key(2), &lookup).await, log_host(1));

    // fjall creates one directory under `keyspaces` per keyspace as it creates the keyspace.
    let keyspaces = || {
        std::fs::read_dir(store.path().join("keyspaces"))
            .expect("the store's keyspaces")
            .count()
    };
    let before = keyspaces();
    let mut unwritten = log
        .fold(Vec::<Record<Unwritten>>::push)
        .await
        .expect("the fold of a topic nobody wrote");
    assert!(unwritten.borrow().is_empty());

    let mut writer = log.writer::<Unwritten>();
    let refusal = writer
        .append(&Unwritten)
        .await
        .expect_err("a refused append");
    assert!(matches!(refusal, Error::Refused { .. }), "{refusal}");
    let refusal = log
        .writer::<Note>()
        .append(&Note("elsewhere".into()))
        .await
        .expect_err("a topic the function refuses");
    assert!(matches!(refusal, Error::Refused { .. }), "{refusal}");
    assert_eq!(
        keyspaces(),
        before,
        "a read or a refused append created storage"
    );

    allowed.store(true, Ordering::SeqCst);
    let first = writer
        .append(&Unwritten)
        .await
        .expect("the same writer, now authorized");
    assert_eq!(
        keyspaces(),
        before + 1,
        "an append creates the topic's keyspace"
    );
    let live = reached(&mut unwritten, "the first record, live", |records| {
        records.len() == 1
    })
    .await;
    assert_eq!(live[0].offset, first);

    allowed.store(false, Ordering::SeqCst);
    let refusal = writer
        .append(&Unwritten)
        .await
        .expect_err("refused again on the same writer");
    assert!(matches!(refusal, Error::Refused { .. }), "{refusal}");

    router.shutdown().await.expect("the router stops");
}

// A log found empty again, as when its host's store is replaced, restarts the fold from
// `S::default()`: the value becomes the new log's records alone, and the writer reconnects to it.
#[tokio::test(flavor = "multi_thread")]
async fn fold_restarts_when_the_log_is_found_empty_again() {
    let lookup = MemoryLookup::new();
    let (first, second) = (
        tempfile::tempdir().expect("a directory"),
        tempfile::tempdir().expect("a directory"),
    );
    let (router, _server) = serve(key(1), &lookup, first.path(), |_, _| true).await;
    let log = Log::new(endpoint(key(2), &lookup).await, log_host(1));
    let mut writer = log.writer::<Note>();
    writer.append(&Note("one".into())).await.expect("an append");
    writer.append(&Note("two".into())).await.expect("an append");
    let mut folded = log.fold(Vec::<Record<Note>>::push).await.expect("the fold");
    assert_eq!(texts(&folded.borrow_and_update()), ["one", "two"]);

    router.shutdown().await.expect("the router stops");
    let (router, _server) = serve(key(1), &lookup, second.path(), |_, _| true).await;
    let again = writer
        .append(&Note("again".into()))
        .await
        .expect("an append to the new log");
    let refolded = reached(&mut folded, "the new log's records alone", |notes| {
        texts(notes) == ["again"]
    })
    .await;
    assert_eq!(refolded[0].offset, again);

    router.shutdown().await.expect("the router stops");
}

// A writer appends more payloads together than its stream buffers, over a connection: each is
// answered in its place, the log holds them in the order given, and a conditional writer's
// payloads each follow the one before.
#[tokio::test(flavor = "multi_thread")]
async fn payloads_appended_together_are_stored_in_order() {
    let lookup = MemoryLookup::new();
    let store = tempfile::tempdir().expect("a directory");
    let (router, _server) = serve(key(1), &lookup, store.path(), |_, _| true).await;
    let log = Log::new(endpoint(key(2), &lookup).await, log_host(1));

    let notes: Vec<Note> = (0..200).map(|index| Note(index.to_string())).collect();
    let appended = log.writer::<Note>().append_all(&notes).await;
    let offsets: Vec<Offset> = appended
        .into_iter()
        .map(|offset| offset.expect("an offset"))
        .collect();
    assert_eq!(offsets.len(), notes.len());
    assert!(offsets.is_sorted());

    let last = offsets.last().copied();
    let conditional = [Note("first".into()), Note("second".into())];
    let appended = log
        .writer::<Note>()
        .after(last)
        .append_all(&conditional)
        .await;
    assert!(appended.iter().all(Result::is_ok), "{appended:?}");
    let stale = log
        .writer::<Note>()
        .after(last)
        .append_all(&[Note("third".into()), Note("fourth".into())])
        .await;
    assert!(
        stale
            .iter()
            .all(|refusal| matches!(refusal, Err(Error::Conflict { .. }))),
        "{stale:?}"
    );

    let folded = log.fold(Vec::<Record<Note>>::push).await.expect("the fold");
    let expected: Vec<String> = (0..200)
        .map(|index| index.to_string())
        .chain(["first".into(), "second".into()])
        .collect();
    assert_eq!(texts(&folded.borrow()), expected);
    router.shutdown().await.expect("the router stops");
}

/// Counts the events at a level and above.
struct Count(tracing::Level, Arc<AtomicUsize>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Count {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if *event.metadata().level() <= self.0 {
            self.1.fetch_add(1, Ordering::SeqCst);
        }
    }
}

// A record that fails to decode, at its topic's own version, is skipped and logged at `error`: a
// live fold keeps the records around it, and a fold started after it folds the topic's history
// without it. One such record therefore ends no fold and fails no host's start.
#[tokio::test]
async fn fold_skips_a_record_that_fails_to_decode() {
    use tracing_subscriber::layer::SubscriberExt as _;

    let host = endpoint(key(1), &MemoryLookup::new()).await;
    let errors = Arc::new(AtomicUsize::new(0));
    let count = Count(tracing::Level::ERROR, Arc::clone(&errors));
    let _subscriber = tracing::subscriber::set_default(tracing_subscriber::registry().with(count));

    let store = tempfile::tempdir().expect("a directory");
    let server = Server::open(store.path(), |_, _| true).expect("the store");
    let log = server.client(&host);
    let mut notes = log.writer::<Note>();
    notes
        .append(&Note("before".into()))
        .await
        .expect("an append");
    let mut live = log.fold(Vec::<Record<Note>>::push).await.expect("the fold");
    assert_eq!(texts(&live.borrow()), ["before"]);

    log.writer::<Undecodable>()
        .append(&Undecodable(u64::MAX))
        .await
        .expect("an append");
    notes
        .append(&Note("after".into()))
        .await
        .expect("an append");
    reached(&mut live, "the record after", |notes| notes.len() == 2).await;
    assert_eq!(texts(&live.borrow()), ["before", "after"]);
    assert_eq!(errors.load(Ordering::SeqCst), 1, "the live fold logs it");

    let started = log.fold(Vec::<Record<Note>>::push).await;
    let started = started.expect("a fold started after the record");
    assert_eq!(texts(&started.borrow()), ["before", "after"]);
    assert_eq!(errors.load(Ordering::SeqCst), 2, "and so does the new one");
}

// Appends log nothing at `info` and above, the levels a host's journal receives, from a remote
// writer and from the log's own host in process, while a fold follows them: a host that forwards
// its journal to the log appends nothing that its appends cause.
#[tokio::test]
async fn appends_emit_no_event_the_journal_receives() {
    use tracing_subscriber::layer::SubscriberExt as _;

    let events = Arc::new(AtomicUsize::new(0));
    let _subscriber = tracing::subscriber::set_default(
        tracing_subscriber::registry().with(Count(tracing::Level::INFO, Arc::clone(&events))),
    );
    tracing::info!("counted");
    assert_eq!(events.load(Ordering::SeqCst), 1);

    let lookup = MemoryLookup::new();
    let store = tempfile::tempdir().expect("a directory");
    let (router, server) = serve(key(1), &lookup, store.path(), |_, _| true).await;
    let remote = Log::new(endpoint(key(2), &lookup).await, log_host(1));
    let own = server.client(router.endpoint());
    let mut writers = [remote.writer::<Note>(), own.writer::<Note>()];
    let mut notes = remote
        .fold(Vec::<Record<Note>>::push)
        .await
        .expect("a fold");
    for writer in &mut writers {
        writer
            .append(&Note("open".into()))
            .await
            .expect("an append");
    }

    let before = events.load(Ordering::SeqCst);
    for index in 0..50 {
        for writer in &mut writers {
            writer
                .append(&Note(index.to_string()))
                .await
                .expect("an append");
        }
    }
    reached(&mut notes, "every note", |notes| notes.len() == 102).await;
    assert_eq!(events.load(Ordering::SeqCst), before);
    router.shutdown().await.expect("the router stops");
}

/// A payload of a second topic, so a follower reads records of several topics in offset order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Mark(u32);

impl Format for Mark {
    const NAME: &'static str = "a mark";
}

impl Payload for Mark {
    const TOPIC: &'static str = "mark";
}

/// Returns every record of [`Note`]'s and [`Mark`]'s topics `log` holds, each as its offset,
/// time, author and payload's bytes, in offset order.
async fn every(log: &Log) -> Vec<Record<Vec<u8>>> {
    let notes = log
        .fold(Vec::<Record<Note>>::push)
        .await
        .expect("the notes");
    let marks = log
        .fold(Vec::<Record<Mark>>::push)
        .await
        .expect("the marks");
    let mut records: Vec<Record<Vec<u8>>> = notes
        .borrow()
        .iter()
        .map(|record| Record {
            offset: record.offset,
            time: record.time,
            author: record.author,
            payload: record.payload.encode(),
        })
        .chain(marks.borrow().iter().map(|record| Record {
            offset: record.offset,
            time: record.time,
            author: record.author,
            payload: record.payload.encode(),
        }))
        .collect();
    records.sort_by_key(|record| record.offset);
    records
}

// A log moves from its leader to its follower: the follower copies every record of every topic
// at its offset, with its time and author, then each live record; the leader ends the log once
// the follower has read every record, and takes no append after; the follower leads from the
// end marker, and once its server binds the log's key, a writer and a fold of the leader carry on
// against it from their offsets. The former leader's store is a replica, and an endpoint outside
// the followers is refused.
#[tokio::test(flavor = "multi_thread")]
async fn log_moves_to_its_follower_with_every_record_at_its_offset() {
    let lookup = MemoryLookup::new();
    let (first, second) = (
        tempfile::tempdir().expect("a directory"),
        tempfile::tempdir().expect("a directory"),
    );
    let (writer_key, follower_key) = (key(2), key(3));
    let writer_id = writer_key.public();
    let follower_id = follower_key.public();
    let leader = Server::open(first.path(), |_, _| true)
        .expect("the store")
        .follows(move |endpoint| (*endpoint == follower_id).then_some(log::Follower::Successor));
    let host = endpoint(key(1), &lookup).await;
    lookup.add_endpoint_info(host.addr());
    let router = Router::builder(host)
        .accept(log::ALPN, leader.clone())
        .spawn();
    let log = Log::new(endpoint(writer_key, &lookup).await, log_host(1));
    let mut notes = log.writer::<Note>();
    let mut marks = log.writer::<Mark>();
    for index in 0..300 {
        notes
            .append(&Note(index.to_string()))
            .await
            .expect("an append");
        if index % 3 == 0 {
            marks.append(&Mark(index)).await.expect("an append");
        }
    }
    let mut folded = log.fold(Vec::<Record<Note>>::push).await.expect("the fold");

    let follower_endpoint = endpoint(follower_key, &lookup).await;
    lookup.add_endpoint_info(follower_endpoint.addr());
    let outsider = endpoint(key(4), &lookup).await;
    assert_eq!(
        log::server::ask(&outsider, log_host(1), log::ANSWER).await,
        log::server::Asked::Refused
    );
    assert_eq!(
        log::server::ask(&follower_endpoint, log_host(1), log::ANSWER).await,
        log::server::Asked::Opened
    );
    Server::create_replica(second.path()).expect("the replica");
    let follower = Server::open(second.path(), |_, _| true).expect("the replica's store");
    assert_eq!(follower.mode(), log::server::Mode::Replica);
    let following = {
        let (follower, endpoint) = (follower.clone(), follower_endpoint.clone());
        tokio::spawn(async move {
            let ended = follower.follow(&endpoint, log_host(1)).await?;
            ended.acknowledge().await;
            Ok::<_, Error>(())
        })
    };
    let replica = Log::new(follower_endpoint.clone(), log_host(1))
        .reading_from(&follower.client(&follower_endpoint));
    let live = notes.append(&Note("live".into())).await.expect("an append");
    let mut copied = replica
        .fold(Vec::<Record<Note>>::push)
        .await
        .expect("the replica's fold");
    reached(&mut copied, "the live record copied", |copied| {
        copied.last().is_some_and(|last| last.offset == live)
    })
    .await;

    let acknowledged = leader.hand_over(log::ANSWER).await.expect("the handover");
    assert!(acknowledged);
    following
        .await
        .expect("the follower's task")
        .expect("the follow");
    assert_eq!(leader.mode(), log::server::Mode::Replica);
    assert_eq!(follower.mode(), log::server::Mode::Leader);
    let refused = tokio::time::timeout(
        Duration::from_millis(500),
        leader
            .client(&outsider)
            .writer::<Note>()
            .append(&Note("late".into())),
    )
    .await;
    assert!(!matches!(refused, Ok(Ok(_))), "{refused:?}");
    let held = every(&log).await;
    assert_eq!(every(&follower.client(&follower_endpoint)).await, held);
    assert!(held.iter().all(|record| record.author == writer_id));

    router.shutdown().await.expect("the router stops");
    let moved = endpoint(key(1), &lookup).await;
    lookup.add_endpoint_info(moved.addr());
    let router = Router::builder(moved)
        .accept(log::ALPN, follower.clone())
        .spawn();
    let after = notes
        .append(&Note("after".into()))
        .await
        .expect("an append");
    assert_eq!(
        u64::from(after),
        u64::try_from(held.len()).expect("a count")
    );
    let notes_after = reached(&mut folded, "the fold carries on", |notes| {
        notes.last().is_some_and(|last| last.offset == after)
    })
    .await;
    let offsets: Vec<Offset> = notes_after.iter().map(|note| note.offset).collect();
    assert!(offsets.is_sorted());
    assert_eq!(notes_after.len(), 302);
    router.shutdown().await.expect("the router stops");
}
