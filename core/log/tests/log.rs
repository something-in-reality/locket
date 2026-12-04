//! The log in process: a server on one iroh endpoint over fjall in a temporary directory, and its
//! clients on others, every endpoint on loopback with relays disabled.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::FutureExt as _;
use identity::{EndpointId, Format, Host, Id, SecretKey};
use iroh::protocol::Router;
use log::server::Role;
use log::server::Server;
use log::{Authorizer, Batch, Error, Log, Offset, Payload, Record, Topic, Writer};
use net::{Endpoint, Loopback};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

/// A test topic's payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Note(String);

impl Format for Note {
    const NAME: &'static str = "a note";
}

impl Payload for Note {
    const TOPIC: Topic = Topic::from_static("note");
}

/// A note of the format version after [`Note`]'s, on [`Note`]'s topic: a text and a count.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Newer(String, u32);

impl Format for Newer {
    const NAME: &'static str = "a newer note";
    const VERSION: u32 = 2;
}

impl Payload for Newer {
    const TOPIC: Topic = Note::TOPIC;
}

/// A payload on [`Note`]'s topic at [`Note`]'s version whose bytes fail to decode as a `Note`:
/// what a writer whose format changed without its version appends.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Undecodable(u64);

impl Format for Undecodable {
    const NAME: &'static str = "an undecodable note";
}

impl Payload for Undecodable {
    const TOPIC: Topic = Note::TOPIC;
}

/// A payload of a topic nobody writes until the test authorizes it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Unwritten;

impl Format for Unwritten {
    const NAME: &'static str = "an unwritten record";
}

impl Payload for Unwritten {
    const TOPIC: Topic = Topic::from_static("unwritten");
}

/// Returns the key of `seed`.
fn key(seed: u8) -> SecretKey {
    SecretKey::from_bytes(&[seed; 32])
}

/// Returns the id of the store host whose endpoint binds the key of `seed`, read as a membership
/// holds it.
fn store_host(seed: u8) -> Id<Host> {
    key(seed).public().to_string().parse().expect("an id")
}

/// Runs `server`, whose host's endpoint is `host`, among the store hosts of `seeds`.
fn run(server: &Server, host: &Endpoint, seeds: &[u8]) {
    let (server, host) = (server.clone(), host.clone());
    let stores: Vec<_> = seeds.iter().copied().map(store_host).collect();
    tokio::spawn(async move { server.run(&host, stores).await });
}

/// Binds an endpoint under `key` on `network`.
async fn endpoint(network: &Loopback, key: SecretKey) -> Endpoint {
    let builder = net::Builder::new(key, None)
        .loopback(network)
        .admit(net::Open);
    builder.bind().await.expect("an endpoint")
}

/// Serves a log over the store in `dir` on an endpoint under `key`, and returns the router, the
/// server and the endpoint.
async fn serve(
    network: &Loopback,
    key: SecretKey,
    dir: &std::path::Path,
    appends: impl Fn(&EndpointId, &Topic) -> bool + Send + Sync + 'static,
) -> (Router, Server, Endpoint) {
    let host = endpoint(network, key).await;
    let server = Server::open(dir, host.id(), Admits(appends)).expect("the store");
    let router = host.router().accept(log::ALPN, server.clone()).spawn();
    run(&server, &host, &[]);
    (router, server, host)
}

/// An authorizer whose function answers appends, that lets every principal read, and that lets
/// none follow the log and names no leader.
struct Admits<A>(A);

impl<A> Authorizer for Admits<A>
where
    A: Fn(&EndpointId, &Topic) -> bool + Send + Sync + 'static,
{
    fn appends(&self, principal: &EndpointId, topic: &Topic) -> bool {
        (self.0)(principal, topic)
    }

    fn reads(&self, _: &EndpointId, _: &Topic) -> bool {
        true
    }

    fn follows(&self, _: &EndpointId) -> bool {
        false
    }

    fn leader(&self, _: &Topic, _: &[u8]) -> Option<EndpointId> {
        None
    }
}

/// Lets every principal append.
fn everyone(_: &EndpointId, _: &Topic) -> bool {
    true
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

/// Commits `payload` alone through `writer` and returns its offset.
async fn put<T: Payload>(writer: &Writer, payload: &T) -> log::Result<Offset> {
    let committed = writer.commit(Batch::new().put(payload)).await;
    committed.map(|offsets| offsets.start)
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
    let network = Loopback::default();
    let (writer, reader) = (key(2), key(3));
    let writer_id = writer.public();
    let store = tempfile::tempdir().expect("a directory");
    let host_id = key(1).public();
    let (router, server, host) = serve(&network, key(1), store.path(), move |author, _| {
        [writer_id, host_id].contains(author)
    })
    .await;

    let appending = Log::new(endpoint(&network, writer).await, [store_host(1)]);
    let notes = appending.writer();
    let newer = appending.writer();
    let one = put(&notes, &Note("one".into())).await.expect("an append");
    put(&newer, &Newer("from a newer build".into(), 1))
        .await
        .expect("an append");
    let two = put(&notes, &Note("two".into())).await.expect("an append");
    assert!(one < two, "{one} then {two}");

    let reading = Log::new(endpoint(&network, reader).await, [store_host(1)]);
    let mut folded = reading
        .fold(Vec::<Record<Note>>::push)
        .await
        .expect("the fold");
    assert_eq!(texts(&folded.borrow()), ["one", "two"]);
    put(&newer, &Newer("live, from a newer build".into(), 1))
        .await
        .expect("an append");
    let three = put(&notes, &Note("three".into())).await.expect("an append");
    let live = reached(&mut folded, "a live record", |notes| notes.len() == 3).await;
    assert_eq!(texts(&live), ["one", "two", "three"]);
    assert_eq!(
        live.iter().map(|note| note.offset).collect::<Vec<_>>(),
        [one, two, three]
    );
    assert!(live.iter().all(|note| note.author == writer_id));
    assert!(live.is_sorted_by_key(|note| note.time));

    let dropped = put(&notes, &Note("dropped".into())).now_or_never();
    assert!(
        dropped.is_none(),
        "an append answered within its first poll: {dropped:?}"
    );
    let four = put(&notes, &Note("four".into())).await.expect("an append");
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

    let local = put(&server.client(&host).writer(), &Note("local".into()))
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

// Two writers plan against the same newest record: the first conditional record is stored,
// the second is refused naming the record that moved the topic, and stores nothing; a record that
// names the new newest record is stored. A conditional record of an empty topic expects none, and
// an unconditional record is stored past every condition. A batch whose second record's condition
// fails stores nothing, its first record included.
#[tokio::test(flavor = "multi_thread")]
async fn a_stale_conditional_record_is_refused() {
    let network = Loopback::default();
    let store = tempfile::tempdir().expect("a directory");
    let (router, _server, _host) = serve(&network, key(1), store.path(), |_, _| true).await;
    let (one, two) = (
        Log::new(endpoint(&network, key(2)).await, [store_host(1)]).writer(),
        Log::new(endpoint(&network, key(3)).await, [store_host(1)]).writer(),
    );
    let after = |note: &str, newest| Batch::new().put_after(&Note(note.into()), newest).clone();

    let first = one.commit(&after("first", None)).await;
    let first = first.expect("a record of an empty topic").start;
    let refused = two.commit(&after("also first", None)).await;
    let refused = refused.expect_err("a stale record");
    assert!(
        matches!(refused, Error::Conflict { expected: None, found } if found == first),
        "{refused}"
    );

    let second = one.commit(&after("second", Some(first))).await;
    let second = second.expect("a fresh record").start;
    let refused = two.commit(&after("from a stale plan", Some(first))).await;
    let refused = refused.expect_err("a stale record");
    assert!(
        matches!(
            refused,
            Error::Conflict { expected: Some(expected), found }
                if expected == first && found == second
        ),
        "{refused}"
    );
    let third = put(&two, &Note("unconditional".into())).await;
    let third = third.expect("an unconditional record");
    let mut batch = Batch::new();
    batch
        .put(&Mark(1))
        .put_after(&Note("from a stale plan".into()), Some(second));
    let refused = two.commit(&batch).await.expect_err("a stale batch");
    assert!(
        matches!(refused, Error::Conflict { expected: Some(expected), found } if expected == second && found == third),
        "{refused}"
    );
    let fourth = one.commit(&after("fresh again", Some(third))).await;
    let fourth = fourth.expect("a fresh record").start;
    assert!(first < second && second < third && third < fourth);

    let notes = Log::new(endpoint(&network, key(4)).await, [store_host(1)]);
    let marks = notes
        .fold(Vec::<Record<Mark>>::push)
        .await
        .expect("the fold");
    assert!(marks.borrow().is_empty(), "the stale batch stored its mark");
    let notes = notes
        .fold(Vec::<Record<Note>>::push)
        .await
        .expect("the fold");
    assert_eq!(
        texts(&notes.borrow()),
        ["first", "second", "unconditional", "fresh again"]
    );
    router.shutdown().await.expect("the router stops");
}

// A record is refused while the log's function says no, and accepted on the same writer the
// moment it says yes; a batch holding a record the function refuses is refused whole. Neither a
// read nor a refused batch creates storage, and the first stored record creates the topic's
// keyspace, which a waiting fold then holds.
#[tokio::test(flavor = "multi_thread")]
async fn record_is_authorized_as_it_arrives() {
    let network = Loopback::default();
    let store = tempfile::tempdir().expect("a directory");
    let allowed = Arc::new(AtomicBool::new(false));
    let writes = {
        let allowed = Arc::clone(&allowed);
        move |_: &EndpointId, topic: &Topic| {
            *topic == Unwritten::TOPIC && allowed.load(Ordering::SeqCst)
        }
    };
    let (router, _server, _host) = serve(&network, key(1), store.path(), writes).await;
    let log = Log::new(endpoint(&network, key(2)).await, [store_host(1)]);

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

    let writer = log.writer();
    let refusal = put(&writer, &Unwritten)
        .await
        .expect_err("a refused append");
    assert!(matches!(refusal, Error::Refused { .. }), "{refusal}");
    let refusal = put(&writer, &Note("elsewhere".into()))
        .await
        .expect_err("a topic the function refuses");
    assert!(matches!(refusal, Error::Refused { .. }), "{refusal}");
    allowed.store(true, Ordering::SeqCst);
    let mixed = writer
        .commit(Batch::new().put(&Unwritten).put(&Note("elsewhere".into())))
        .await;
    let refusal = mixed.expect_err("a batch holding a topic the function refuses");
    assert!(matches!(refusal, Error::Refused { .. }), "{refusal}");
    allowed.store(false, Ordering::SeqCst);
    assert_eq!(
        keyspaces(),
        before,
        "a read or a refused append created storage"
    );

    allowed.store(true, Ordering::SeqCst);
    let first = put(&writer, &Unwritten)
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
    let refusal = put(&writer, &Unwritten)
        .await
        .expect_err("refused again on the same writer");
    assert!(matches!(refusal, Error::Refused { .. }), "{refusal}");

    router.shutdown().await.expect("the router stops");
}

// A log found empty again, as when its host's store is replaced, restarts the fold from
// `S::default()`: the value becomes the new log's records alone, and the writer reconnects to it.
#[tokio::test(flavor = "multi_thread")]
async fn fold_restarts_when_the_log_is_found_empty_again() {
    let network = Loopback::default();
    let (first, second) = (
        tempfile::tempdir().expect("a directory"),
        tempfile::tempdir().expect("a directory"),
    );
    let (router, _server, _host) = serve(&network, key(1), first.path(), |_, _| true).await;
    let log = Log::new(endpoint(&network, key(2)).await, [store_host(1)]);
    let writer = log.writer();
    put(&writer, &Note("one".into())).await.expect("an append");
    put(&writer, &Note("two".into())).await.expect("an append");
    let mut folded = log.fold(Vec::<Record<Note>>::push).await.expect("the fold");
    assert_eq!(texts(&folded.borrow_and_update()), ["one", "two"]);

    router.shutdown().await.expect("the router stops");
    let (router, _server, _host) = serve(&network, key(1), second.path(), |_, _| true).await;
    let again = put(&writer, &Note("again".into()))
        .await
        .expect("an append to the new log");
    let refolded = reached(&mut folded, "the new log's records alone", |notes| {
        texts(notes) == ["again"]
    })
    .await;
    assert_eq!(refolded[0].offset, again);

    router.shutdown().await.expect("the router stops");
}

// A batch of more records than a stream buffers, over a connection, is stored in its order at
// consecutive offsets, records of several topics interleaved.
#[tokio::test(flavor = "multi_thread")]
async fn batch_is_stored_in_order() {
    let network = Loopback::default();
    let store = tempfile::tempdir().expect("a directory");
    let (router, _server, _host) = serve(&network, key(1), store.path(), |_, _| true).await;
    let log = Log::new(endpoint(&network, key(2)).await, [store_host(1)]);

    let mut batch = Batch::new();
    for index in 0..200 {
        batch.put(&Note(index.to_string())).put(&Mark(index));
    }
    let offsets = log.writer().commit(&batch).await.expect("the batch");
    assert_eq!(offsets.start, Offset::default());
    assert_eq!(offsets.end, Offset::from(400));

    let notes = log.fold(Vec::<Record<Note>>::push).await.expect("the fold");
    let expected: Vec<String> = (0..200).map(|index| index.to_string()).collect();
    assert_eq!(texts(&notes.borrow()), expected);
    let marks = log.fold(Vec::<Record<Mark>>::push).await.expect("the fold");
    let marks = marks.borrow();
    let mark_offsets = marks.iter().map(|mark| u64::from(mark.offset));
    assert!(mark_offsets.eq((0..200).map(|index| 2 * index + 1)));
    router.shutdown().await.expect("the router stops");
}

// A topic named at run time is committed to and folded as a payload's own topic is: records of
// one format on two such topics stay apart, and the typed topic of the same name holds them.
#[tokio::test(flavor = "multi_thread")]
async fn topic_named_at_run_time_is_its_own_topic() {
    let network = Loopback::default();
    let store = tempfile::tempdir().expect("a directory");
    let (router, _server, _host) = serve(&network, key(1), store.path(), |_, _| true).await;
    let log = Log::new(endpoint(&network, key(2)).await, [store_host(1)]);
    let (first, second) = (
        Topic::from_static("app/first"),
        Topic::from_static("app/second"),
    );

    let mut batch = Batch::new();
    batch
        .put_on(first.clone(), &Note("one".into()))
        .put_after_on(second.clone(), &Note("two".into()), None)
        .put(&Note("typed".into()));
    log.writer().commit(&batch).await.expect("the batch");
    let stale = Batch::new()
        .put_after_on(second.clone(), &Note("stale".into()), None)
        .clone();
    let refused = log.writer().commit(&stale).await;
    assert!(
        matches!(refused, Err(Error::Conflict { .. })),
        "{refused:?}"
    );

    for (topic, texts_held) in [
        (first, ["one"]),
        (second, ["two"]),
        (Note::TOPIC, ["typed"]),
    ] {
        let folded = log.fold_on(topic, Vec::<Record<Note>>::push).await;
        assert_eq!(texts(&folded.expect("the fold").borrow()), texts_held);
    }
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
    let network = Loopback::default();
    use tracing_subscriber::layer::SubscriberExt as _;

    let host = endpoint(&network, key(1)).await;
    let errors = Arc::new(AtomicUsize::new(0));
    let count = Count(tracing::Level::ERROR, Arc::clone(&errors));
    let _subscriber = tracing::subscriber::set_default(tracing_subscriber::registry().with(count));

    let store = tempfile::tempdir().expect("a directory");
    let server = Server::open(store.path(), host.id(), Admits(everyone)).expect("the store");
    run(&server, &host, &[]);
    let log = server.client(&host);
    let notes = log.writer();
    put(&notes, &Note("before".into()))
        .await
        .expect("an append");
    let mut live = log.fold(Vec::<Record<Note>>::push).await.expect("the fold");
    assert_eq!(texts(&live.borrow()), ["before"]);

    put(&log.writer(), &Undecodable(u64::MAX))
        .await
        .expect("an append");
    put(&notes, &Note("after".into())).await.expect("an append");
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
    let network = Loopback::default();
    use tracing_subscriber::layer::SubscriberExt as _;

    let events = Arc::new(AtomicUsize::new(0));
    let _subscriber = tracing::subscriber::set_default(
        tracing_subscriber::registry().with(Count(tracing::Level::INFO, Arc::clone(&events))),
    );
    tracing::info!("counted");
    assert_eq!(events.load(Ordering::SeqCst), 1);

    let store = tempfile::tempdir().expect("a directory");
    let (router, server, host) = serve(&network, key(1), store.path(), |_, _| true).await;
    let remote = Log::new(endpoint(&network, key(2)).await, [store_host(1)]);
    let own = server.client(&host);
    let writers = [remote.writer(), own.writer()];
    let mut notes = remote
        .fold(Vec::<Record<Note>>::push)
        .await
        .expect("a fold");
    for writer in &writers {
        put(writer, &Note("open".into())).await.expect("an append");
    }

    let before = events.load(Ordering::SeqCst);
    for index in 0..50 {
        for writer in &writers {
            put(writer, &Note(index.to_string()))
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
    const TOPIC: Topic = Topic::from_static("mark");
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

/// A record naming the endpoint of the key of its seed to lead the log.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Leader(u8);

impl Format for Leader {
    const NAME: &'static str = "a leader";
}

impl Payload for Leader {
    const TOPIC: Topic = Topic::from_static("leader");
}

/// The authorizer of a log that moves: every principal appends, reads and follows, and a
/// [`Leader`] names its endpoint.
struct Moves;

impl Authorizer for Moves {
    fn appends(&self, _: &EndpointId, _: &Topic) -> bool {
        true
    }

    fn reads(&self, _: &EndpointId, _: &Topic) -> bool {
        true
    }

    fn follows(&self, _: &EndpointId) -> bool {
        true
    }

    fn leader(&self, topic: &Topic, payload: &[u8]) -> Option<EndpointId> {
        let leader = (*topic == Leader::TOPIC).then(|| Leader::decode(payload).ok());
        leader.flatten().map(|Leader(seed)| key(seed).public())
    }
}

/// Serves and runs the store in `dir` of the store host whose key is the key of `seed` on
/// `network`, among the store hosts 5 and 6, and returns its server and router.
async fn moving(network: &Loopback, seed: u8, dir: &std::path::Path) -> (Server, Router) {
    let host = endpoint(network, key(seed)).await;
    let server = Server::open(dir, host.id(), Moves).expect("the store");
    let router = host.router().accept(log::ALPN, server.clone()).spawn();
    run(&server, &host, &[5, 6]);
    (server, router)
}

// A log moves to the replica a record names: the replica copies every record of every topic at
// its offset, with its time and author; the record naming it is the last its former leader
// takes; it leads from the record after, and a writer and a fold of the log carry on against it
// from their offsets, while the former leader follows it as a replica.
#[tokio::test(flavor = "multi_thread")]
async fn log_moves_to_the_replica_a_record_names_with_every_record_at_its_offset() {
    let network = Loopback::default();
    let (first, second) = (
        tempfile::tempdir().expect("a directory"),
        tempfile::tempdir().expect("a directory"),
    );
    let (leader, leading) = moving(&network, 5, first.path()).await;
    let log = Log::new(
        endpoint(&network, key(2)).await,
        [store_host(5), store_host(6)],
    );
    let (notes, marks) = (log.writer(), log.writer());
    for index in 0..300 {
        put(&notes, &Note(index.to_string()))
            .await
            .expect("an append");
        if index % 3 == 0 {
            put(&marks, &Mark(index)).await.expect("an append");
        }
    }
    let mut folded = log.fold(Vec::<Record<Note>>::push).await.expect("the fold");

    let replica = second.path().join("log");
    Server::create_replica(&replica).expect("the replica");
    let (follower, following) = moving(&network, 6, &replica).await;
    assert_eq!(follower.role(), Role::Replica);
    let moved = put(&marks, &Leader(6)).await.expect("the record naming it");
    let after = put(&notes, &Note("after".into())).await.expect("an append");
    assert_eq!(after, moved.next());
    assert_eq!(follower.role(), Role::Leader);
    let replica = async {
        while leader.role() != Role::Replica {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(WAIT, replica)
        .await
        .expect("the former leader follows");
    let held = every(&log).await;
    assert!(held.iter().all(|record| record.author == key(2).public()));
    let copy = leader.client(&endpoint(&network, key(4)).await);
    let copied = tokio::time::timeout(WAIT, async {
        loop {
            let copied = every(&copy).await;
            if copied.len() == held.len() {
                return copied;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    assert_eq!(copied.await.expect("the former leader's copy"), held);

    let notes_after = reached(&mut folded, "the fold carries on", |notes| {
        notes.last().is_some_and(|last| last.offset == after)
    })
    .await;
    assert!(notes_after.iter().map(|note| note.offset).is_sorted());
    assert_eq!(notes_after.len(), 301);
    leading.shutdown().await.expect("the router stops");
    following.shutdown().await.expect("the router stops");
}

// A table reads its own writes: a set and a delete each return once the table holds them, a
// second table of the topic folds the same values, and its entries are each set and delete in the
// log's order, from the first or after an offset.
#[tokio::test(flavor = "multi_thread")]
async fn a_table_holds_each_keys_newest_value() {
    let network = Loopback::default();
    use bytes::Bytes;
    use futures_util::StreamExt as _;
    use log::Entry;

    let store = tempfile::tempdir().expect("a directory");
    let (router, _server, _host) = serve(&network, key(1), store.path(), everyone).await;
    let log = Log::new(endpoint(&network, key(2)).await, [store_host(1)]);
    let topic = Topic::from_static("runner/site/notes");
    let notes = log.table(topic.clone()).await.expect("the table");
    assert!(notes.keys().is_empty());

    let first = notes
        .set("page", Bytes::from_static(b"one"))
        .await
        .expect("a set");
    assert_eq!(notes.get("page"), Some(Bytes::from_static(b"one")));
    let second = notes
        .set("page", Bytes::from_static(b"two"))
        .await
        .expect("a set");
    notes
        .set("index", Bytes::from_static(b"0"))
        .await
        .expect("a set");
    assert_eq!(notes.get("page"), Some(Bytes::from_static(b"two")));
    assert_eq!(notes.keys(), ["index", "page"]);
    let deleted = notes.delete("index").await.expect("a delete");
    assert_eq!(notes.get("index"), None);
    assert_eq!(notes.keys(), ["page"]);

    let other = Log::new(endpoint(&network, key(3)).await, [store_host(1)]);
    let read = other.table(topic).await.expect("the table");
    assert_eq!(read.keys(), ["page"]);
    assert_eq!(read.get("page"), Some(Bytes::from_static(b"two")));

    let entry = |key: &str, value: Option<&'static [u8]>| Entry {
        key: key.to_owned(),
        value: value.map(Bytes::from_static),
    };
    let entries: Vec<_> = read.entries(None).take(4).collect().await;
    let entries: Vec<_> = entries
        .into_iter()
        .map(|entry| entry.expect("an entry"))
        .collect();
    assert_eq!(entries[0], (first, entry("page", Some(b"one"))));
    assert_eq!(entries[3], (deleted, entry("index", None)));
    let after = read.entries(Some(second)).next().await;
    let after = after.expect("an entry").expect("an entry");
    assert_eq!(after.1, entry("index", Some(b"0")));
    router.shutdown().await.expect("the router stops");
}

// A subscription to a topic the principal does not read is refused, and a fold of it ends with
// the refusal; another topic reads as before.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_the_authorizer_refuses_is_refused() {
    let network = Loopback::default();
    struct Reads(Topic);

    impl Authorizer for Reads {
        fn appends(&self, _: &EndpointId, _: &Topic) -> bool {
            true
        }

        fn reads(&self, _: &EndpointId, topic: &Topic) -> bool {
            *topic == self.0
        }

        fn follows(&self, _: &EndpointId) -> bool {
            false
        }

        fn leader(&self, _: &Topic, _: &[u8]) -> Option<EndpointId> {
            None
        }
    }

    let store = tempfile::tempdir().expect("a directory");
    let host = endpoint(&network, key(1)).await;
    let server = Server::open(store.path(), host.id(), Reads(Note::TOPIC)).expect("the store");
    let router = host.router().accept(log::ALPN, server.clone()).spawn();
    run(&server, &host, &[]);
    let log = Log::new(endpoint(&network, key(2)).await, [store_host(1)]);
    put(&log.writer(), &Mark(1)).await.expect("an append");
    let refused = log.fold(Vec::<Record<Mark>>::push).await;
    assert!(matches!(refused, Err(Error::Refused { .. })), "{refused:?}");
    log.fold(Vec::<Record<Note>>::push).await.expect("the fold");
    router.shutdown().await.expect("the router stops");
}

// A log whose endpoint admits no peer refuses a writer's commit and a reader's fold at once, as
// its endpoint's refusal, which no retry outlasts.
#[tokio::test]
async fn a_request_the_logs_endpoint_refuses_fails_at_once() {
    let network = Loopback::default();
    let store = tempfile::tempdir().expect("a directory");
    let host = net::Builder::new(key(1), None).loopback(&network);
    let host = host.bind().await.expect("an endpoint");
    let server = Server::open(store.path(), host.id(), Admits(everyone)).expect("the store");
    let router = host.router().accept(log::ALPN, server).spawn();
    let log = Log::new(endpoint(&network, key(2)).await, [store_host(1)]);
    let refused = |error: &Error| {
        matches!(error, Error::Net(net::Error::Refused { peer, alpn })
            if *peer == key(1).public() && *alpn == log::ALPN)
            && error.is_refused()
            && !error.is_transient()
    };

    let started = std::time::Instant::now();
    let committed = put(&log.writer(), &Note("one".into())).await;
    assert!(committed.as_ref().is_err_and(refused), "{committed:?}");
    let folded = log.fold(Vec::<Record<Note>>::push).await;
    assert!(folded.as_ref().is_err_and(refused), "{:?}", folded.err());
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    router.shutdown().await.expect("the router stops");
}
