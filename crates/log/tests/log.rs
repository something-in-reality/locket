//! The log in process: a server on one iroh endpoint over fjall in a temporary directory, and its
//! clients on others, every endpoint on loopback with relays disabled.

use std::collections::BTreeMap;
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
    let access = Access(BTreeMap::from([(
        Note::TOPIC.to_owned(),
        [writer_id, id].into(),
    )]));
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
