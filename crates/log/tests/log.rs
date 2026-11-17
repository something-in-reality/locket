//! The log in process: a server on one iroh endpoint over fjall in a temporary directory, and its
//! clients on others, every endpoint on loopback with relays disabled.

use std::pin::pin;

use futures_util::{FutureExt as _, StreamExt as _};
use identity::{Format, SecretKey};
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, RelayMode};
use log::server::Server;
use log::{Access, Error, Log, Offset, Payload, Record};
use serde::{Deserialize, Serialize};

/// A test topic's payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Note(String);

impl Format for Note {
    const NAME: &'static str = "a note";
}

impl Payload for Note {
    const TOPIC: &'static str = "note";
}

/// A note of a format version newer than [`Note`] reads, on [`Note`]'s topic: its encoding
/// declares version 2.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Newer(String);

impl Format for Newer {
    const NAME: &'static str = "a newer note";

    /// Writes version 2, as postcard writes an enum's second variant, then the value.
    fn encode(&self) -> Vec<u8> {
        let mut bytes = vec![1];
        bytes.extend(&Note(self.0.clone()).encode()[1..]);
        bytes
    }
}

impl Payload for Newer {
    const TOPIC: &'static str = Note::TOPIC;
}

/// A note on one app's topic, which the app's prefix names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Check(String);

impl Format for Check {
    const NAME: &'static str = "a check";
}

impl Payload for Check {
    const TOPIC: &'static str = "app/status/checks";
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

/// Returns the notes' texts.
fn texts(notes: &[Record<Note>]) -> Vec<&str> {
    notes.iter().map(|note| note.payload.0.as_str()).collect()
}

// A writer appends; a fold catches up on the history and then sees a live record; a subscription
// yields the records; an append dropped once its payload is sent leaves the next append's answer
// its own; a writer outside the topic's writers is refused; and the log's own host writes in
// process, as its own endpoint.
#[tokio::test(flavor = "multi_thread")]
async fn writer_appends_and_readers_follow() {
    let key = |seed: u8| SecretKey::from_bytes(&[seed; 32]);
    let (writer, reader) = (key(2), key(3));
    let writer_id = writer.public();
    let lookup = MemoryLookup::new();
    let store = tempfile::tempdir().expect("a directory");
    let host = endpoint(key(1), &lookup).await;
    lookup.add_endpoint_info(host.addr());
    let id = host.id();
    let access = Access::from_iter([(Note::TOPIC, [writer_id, id])]);
    let server = Server::open(store.path(), access).expect("the store");
    let router = Router::builder(host)
        .accept(log::ALPN, server.clone())
        .spawn();

    let mut appending = Log::new(endpoint(writer, &lookup).await, id)
        .writer::<Note>()
        .await
        .expect("a writer");
    let one = appending
        .append(&Note("one".into()))
        .await
        .expect("an append");
    let two = appending
        .append(&Note("two".into()))
        .await
        .expect("an append");
    assert!(one < two, "{one} then {two}");

    let reading = Log::new(endpoint(reader, &lookup).await, id);
    let mut notes = reading
        .fold::<Note, Vec<Record<Note>>>()
        .await
        .expect("the fold");
    assert_eq!(texts(&notes.borrow()), ["one", "two"]);
    let three = appending
        .append(&Note("three".into()))
        .await
        .expect("an append");
    let folded = notes
        .wait_for(|notes| notes.len() == 3)
        .await
        .expect("a live record")
        .clone();
    assert_eq!(texts(&folded), ["one", "two", "three"]);
    assert_eq!(
        folded.iter().map(|note| note.offset).collect::<Vec<_>>(),
        [one, two, three]
    );
    assert!(folded.iter().all(|note| note.author == writer_id));
    assert!(folded.is_sorted_by_key(|note| note.time));

    let subscribed: Vec<Record<Note>> = reading
        .subscribe::<Note>(Offset::default())
        .take(3)
        .map(|note| note.expect("a record"))
        .collect()
        .await;
    assert_eq!(subscribed, folded);
    let resumed: Vec<Record<Note>> = reading
        .subscribe::<Note>(two)
        .take(2)
        .map(|note| note.expect("a record"))
        .collect()
        .await;
    assert_eq!(texts(&resumed), ["two", "three"]);

    let history = reading
        .history(Note::TOPIC, two)
        .await
        .expect("the history");
    let stored: Vec<Record<Vec<u8>>> = folded[1..]
        .iter()
        .map(|note| Record {
            offset: note.offset,
            time: note.time,
            author: note.author,
            payload: note.payload.encode(),
        })
        .collect();
    assert_eq!(history, stored);
    let followed: Vec<Record<Vec<u8>>> = reading
        .follow(Note::TOPIC, two)
        .take(2)
        .map(|note| note.expect("a record"))
        .collect()
        .await;
    assert_eq!(followed, stored);

    let dropped = appending.append(&Note("dropped".into())).now_or_never();
    assert!(
        dropped.is_none(),
        "an append answered within its first poll"
    );
    let four = appending
        .append(&Note("four".into()))
        .await
        .expect("an append");
    let stored = pin!(reading.subscribe::<Note>(four))
        .next()
        .await
        .expect("a record")
        .expect("a record");
    assert_eq!((stored.offset, stored.payload), (four, Note("four".into())));

    let refusal = reading
        .writer::<Note>()
        .await
        .expect_err("a reader writing");
    assert!(matches!(refusal, Error::Refused { .. }), "{refusal}");

    let local = server
        .client(id)
        .writer::<Note>()
        .await
        .expect("the host's own writer")
        .append(&Note("local".into()))
        .await
        .expect("an append in process");
    let stored = pin!(reading.subscribe::<Note>(local))
        .next()
        .await
        .expect("a record")
        .expect("a record");
    assert_eq!((stored.author, stored.payload), (id, Note("local".into())));

    router.shutdown().await.expect("the router stops");
}

// A fold and a subscription skip a record of a newer version and continue with the next; a writer
// of a prefix writes a topic it begins, and an endpoint outside the prefix's writers is refused;
// a replaced table authorizes the next writer, and a writer already open keeps writing; and a topic
// nobody has written reads as empty without creating storage, until an authorized append creates
// it and the waiting fold sees the record.
#[tokio::test(flavor = "multi_thread")]
async fn readers_skip_newer_versions_and_access_is_replaced() {
    let key = |seed: u8| SecretKey::from_bytes(&[seed; 32]);
    let (app, other) = (key(2), key(3));
    let (app_id, other_id) = (app.public(), other.public());
    let lookup = MemoryLookup::new();
    let store = tempfile::tempdir().expect("a directory");
    let host = endpoint(key(1), &lookup).await;
    lookup.add_endpoint_info(host.addr());
    let id = host.id();
    let access = Access::from_iter([(Note::TOPIC, [app_id]), ("app/status/", [app_id])]);
    let server = Server::open(store.path(), access).expect("the store");
    let router = Router::builder(host)
        .accept(log::ALPN, server.clone())
        .spawn();
    let app = Log::new(endpoint(app, &lookup).await, id);
    let other = Log::new(endpoint(other, &lookup).await, id);

    let mut notes = app.writer::<Note>().await.expect("a writer");
    let mut newer = app.writer::<Newer>().await.expect("a writer");
    notes.append(&Note("one".into())).await.expect("an append");
    newer
        .append(&Newer("from a newer build".into()))
        .await
        .expect("an append");
    let two = notes.append(&Note("two".into())).await.expect("an append");
    let mut folded = other
        .fold::<Note, Vec<Record<Note>>>()
        .await
        .expect("the fold");
    assert_eq!(texts(&folded.borrow()), ["one", "two"]);
    newer
        .append(&Newer("live, from a newer build".into()))
        .await
        .expect("an append");
    notes
        .append(&Note("three".into()))
        .await
        .expect("an append");
    let live = folded
        .wait_for(|notes| notes.len() == 3)
        .await
        .expect("a live record")
        .clone();
    assert_eq!(texts(&live), ["one", "two", "three"]);
    let subscribed: Vec<Record<Note>> = other
        .subscribe::<Note>(Offset::default())
        .take(3)
        .map(|note| note.expect("a record"))
        .collect()
        .await;
    assert_eq!(subscribed, live);
    assert!(subscribed.iter().any(|note| note.offset == two));

    let check = app
        .writer::<Check>()
        .await
        .expect("a writer of the app's prefix")
        .append(&Check("ok".into()))
        .await
        .expect("an append");
    let refusal = other
        .writer::<Check>()
        .await
        .expect_err("an endpoint outside the prefix's writers");
    assert!(matches!(refusal, Error::Refused { .. }), "{refusal}");
    let stored = pin!(other.subscribe::<Check>(Offset::default()))
        .next()
        .await
        .expect("a record")
        .expect("a record");
    assert_eq!((stored.offset, stored.author), (check, app_id));
    let raw = app
        .open("app/status/raw")
        .await
        .expect("a writer of a topic named at run time")
        .append(b"as given")
        .await
        .expect("an append");
    let history = other
        .history("app/status/raw", Offset::default())
        .await
        .expect("the topic's history");
    assert_eq!(
        history
            .iter()
            .map(|record| (record.offset, record.payload.as_slice()))
            .collect::<Vec<_>>(),
        [(raw, b"as given".as_slice())]
    );
    let refusal = other
        .open("app/status/raw")
        .await
        .expect_err("an endpoint outside the prefix's writers");
    assert!(matches!(refusal, Error::Refused { .. }), "{refusal}");

    server.set_access(Access::from_iter([(Note::TOPIC, [other_id])]));
    let four = notes
        .append(&Note("four, by the open writer".into()))
        .await
        .expect("the open writer keeps its authorization");
    let refusal = app
        .writer::<Note>()
        .await
        .expect_err("a writer the replaced table drops");
    assert!(matches!(refusal, Error::Refused { .. }), "{refusal}");
    let five = other
        .writer::<Note>()
        .await
        .expect("a writer the replaced table names")
        .append(&Note("five".into()))
        .await
        .expect("an append");
    let folded = folded
        .wait_for(|notes| notes.len() == 5)
        .await
        .expect("live records")
        .clone();
    assert_eq!(
        folded
            .iter()
            .map(|note| note.offset)
            .skip(3)
            .collect::<Vec<_>>(),
        [four, five]
    );

    // fjall creates one directory under `keyspaces` per keyspace as it creates the keyspace.
    let keyspaces = || {
        std::fs::read_dir(store.path().join("keyspaces"))
            .expect("the store's keyspaces")
            .count()
    };
    let before = keyspaces();
    let mut unwritten = other
        .fold::<Unwritten, Vec<Record<Unwritten>>>()
        .await
        .expect("the fold of a topic nobody wrote");
    assert!(unwritten.borrow().is_empty());
    let refusal = app
        .writer::<Unwritten>()
        .await
        .expect_err("a writer outside the table");
    assert!(matches!(refusal, Error::Refused { .. }), "{refusal}");
    assert_eq!(
        keyspaces(),
        before,
        "a read or a refused writer created storage"
    );

    server.set_access(Access::from_iter([(Unwritten::TOPIC, [other_id])]));
    let first = other
        .writer::<Unwritten>()
        .await
        .expect("a writer the table names")
        .append(&Unwritten)
        .await
        .expect("an append");
    assert_eq!(
        keyspaces(),
        before + 1,
        "an append creates the topic's keyspace"
    );
    let live = unwritten
        .wait_for(|records| records.len() == 1)
        .await
        .expect("the first record, live")
        .clone();
    assert_eq!(live[0].offset, first);

    router.shutdown().await.expect("the router stops");
}

/// A payload of a topic nobody writes.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Unwritten;

impl Format for Unwritten {
    const NAME: &'static str = "an unwritten record";
}

impl Payload for Unwritten {
    const TOPIC: &'static str = "unwritten";
}
