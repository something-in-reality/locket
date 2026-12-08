//! `log`: events by key and by offset, a watch that waits for the next, a conditional publish, a
//! removal; and a topic reached only through the import a request is sent on.

use std::time::Duration;

use kernel::Native;
use kernel::test::Locket;
use locket::log::{Append, Conflict, Expected, Producer, Range, Reader};
use locket::{Client as _, Error, Event as _, Interface, Record, Result, encode};
use tests::{Note, at, client, locket, start};
use tokio::time::Instant;

/// Returns a started locket of one host, which runs `writer`, a producer and reader of
/// [`Note`]'s topic, and `reader`, its reader alone.
async fn one_host(seed: u64) -> Locket {
    let topic = Note::TOPIC;
    let builder = locket(seed, &["one"]);
    let builder = client(
        builder,
        "writer",
        &["one"],
        &[(topic, Interface::Producer), (topic, Interface::Reader)],
    );
    start(client(
        builder,
        "reader",
        &["one"],
        &[(topic, Interface::Reader)],
    ))
    .await
}

/// Returns the native component `name` of `locket`'s host `one`.
fn native(locket: &Locket, name: &str) -> Native {
    locket.host("one").native(name)
}

/// Returns the values of `records`.
fn values(records: Vec<Record<Note>>) -> Vec<Option<Note>> {
    records.into_iter().map(|record| record.value).collect()
}

#[tokio::test(start_paused = true)]
async fn log_returns_each_keys_newest_event_and_the_topics_history_in_order() -> Result<()> {
    let locket = one_host(3).await;
    let writer = native(&locket, "writer");
    let notes = [
        Note::new("a", "1"),
        Note::new("b", "1"),
        Note::new("a", "2"),
    ];
    let mut offsets = Vec::new();
    for note in &notes {
        offsets.push(writer.publish(note).await?);
    }
    assert!(
        offsets.windows(2).all(|pair| pair[0] < pair[1]),
        "{offsets:?}"
    );

    let reader = native(&locket, "reader");
    let newest = reader
        .get::<Note>(&"a".into())
        .await?
        .expect("`a` holds an event");
    assert_eq!(newest.offset, offsets[2]);
    assert_eq!(newest.author, at("writer", "one"));
    assert_eq!(newest.key, "a");
    assert_eq!(newest.value.as_ref(), Some(&notes[2]));
    assert_eq!(reader.get::<Note>(&"c".into()).await?, None);

    let listed = reader.list::<Note>(None, 10).await?;
    assert_eq!(
        values(listed),
        [Some(notes[2].clone()), Some(notes[1].clone())]
    );
    let after = reader.list::<Note>(Some(&"a".into()), 10).await?;
    assert_eq!(values(after), [Some(notes[1].clone())]);
    let limited = reader.list::<Note>(None, 1).await?;
    assert_eq!(values(limited), [Some(notes[2].clone())]);

    let history = reader.range::<Note>(None, 10).await?;
    let read: Vec<u64> = history.iter().map(|record| record.offset).collect();
    assert_eq!(read, offsets);
    assert_eq!(values(history), notes.clone().map(Some));
    let tail = reader.range::<Note>(Some(offsets[0]), 1).await?;
    assert_eq!(values(tail), [Some(notes[1].clone())]);
    let none = reader.range::<Note>(Some(offsets[2]), 10).await?;
    assert!(none.is_empty(), "{none:?}");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_watch_waits_for_the_next_publish() -> Result<()> {
    let locket = one_host(3).await;
    let (writer, reader) = (native(&locket, "writer"), native(&locket, "reader"));
    let first = writer.publish(&Note::new("a", "1")).await?;
    let began = Instant::now();
    let later = async {
        tokio::time::sleep(Duration::from_secs(5)).await;
        writer.publish(&Note::new("b", "1")).await
    };
    let (watched, published) = tokio::join!(reader.watch::<Note>(Some(first), 10), later);
    let (watched, published) = (watched?, published?);
    assert!(began.elapsed() >= Duration::from_secs(5));
    let offsets: Vec<u64> = watched.iter().map(|record| record.offset).collect();
    assert_eq!(offsets, [published]);
    assert_eq!(values(watched), [Some(Note::new("b", "1"))]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_conditional_publish_happens_only_where_the_keys_newest_event_is_as_expected()
-> Result<()> {
    let locket = one_host(3).await;
    let writer = native(&locket, "writer");
    let first = writer
        .publish_if(&Note::new("a", "1"), Expected::Absent)
        .await?;
    let first = first.expect("`a` holds no event");
    let again = writer
        .publish_if(&Note::new("a", "2"), Expected::Absent)
        .await?;
    assert_eq!(again, Err(Conflict(Some(first))));
    let stale = writer
        .publish_if(&Note::new("a", "2"), Expected::At(first + 100))
        .await?;
    assert_eq!(stale, Err(Conflict(Some(first))));
    let none = writer
        .publish_if(&Note::new("b", "1"), Expected::At(first))
        .await?;
    assert_eq!(none, Err(Conflict(None)));

    let second = writer
        .publish_if(&Note::new("a", "2"), Expected::At(first))
        .await?;
    let second = second.expect("`a`'s newest event is at `first`");
    let newest = writer
        .get::<Note>(&"a".into())
        .await?
        .expect("`a` holds an event");
    assert_eq!(
        (newest.offset, newest.value),
        (second, Some(Note::new("a", "2")))
    );
    assert_eq!(writer.get::<Note>(&"b".into()).await?, None);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_removal_is_its_keys_newest_event_and_leaves_the_key_out_of_the_list() -> Result<()> {
    let locket = one_host(3).await;
    let writer = native(&locket, "writer");
    writer.publish(&Note::new("a", "1")).await?;
    let kept = writer.publish(&Note::new("b", "1")).await?;
    let removed = writer.remove::<Note>(&"a".into()).await?;
    assert!(removed > kept);

    let newest = writer
        .get::<Note>(&"a".into())
        .await?
        .expect("`a` holds its removal");
    assert_eq!((newest.offset, newest.value), (removed, None));
    let listed = writer.list::<Note>(None, 10).await?;
    let keys: Vec<String> = listed.into_iter().map(|record| record.key).collect();
    assert_eq!(keys, ["b"]);
    let history = writer.range::<Note>(Some(kept), 10).await?;
    let tail: Vec<(u64, Option<Note>)> = history
        .into_iter()
        .map(|record| (record.offset, record.value))
        .collect();
    assert_eq!(tail, [(removed, None)]);

    let republished = writer
        .publish_if(&Note::new("a", "3"), Expected::Absent)
        .await?;
    assert!(
        republished.is_ok(),
        "a removed key is absent: {republished:?}"
    );
    Ok(())
}

/// Returns the encoding of an append of a note under `name`, as a topic's `producer` sends it.
fn append(name: &str) -> Vec<u8> {
    let note = Note::new(name, "forged");
    encode(&Producer::from(Append {
        key: encode(&note.name),
        value: Some(encode(&note)),
        blobs: Vec::new(),
        expected: Expected::Any,
    }))
}

#[tokio::test(start_paused = true)]
async fn a_request_reaches_only_the_topic_of_the_import_it_is_sent_on() -> Result<()> {
    let locket = one_host(3).await;
    let writer = native(&locket, "writer");
    let other = writer
        .send_bytes("test:other@1", Interface::Producer, append("a"))
        .await;
    assert!(matches!(other, Err(Error::Reject(_))), "{other:?}");
    let read = encode(&Reader::from(Range {
        after: None,
        limit: 10,
        wait: false,
    }));
    let other = writer
        .send_bytes("test:other@1", Interface::Reader, read)
        .await;
    assert!(matches!(other, Err(Error::Reject(_))), "{other:?}");
    assert!(writer.range::<Note>(None, 10).await?.is_empty());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_component_that_only_reads_a_topic_cannot_append_to_it() -> Result<()> {
    let locket = one_host(3).await;
    let reader = native(&locket, "reader");
    let produced = reader
        .send_bytes(Note::TOPIC, Interface::Producer, append("a"))
        .await;
    assert!(
        matches!(produced, Err(Error::Reject(_))),
        "on a producer it lacks: {produced:?}"
    );
    let read = reader
        .send_bytes(Note::TOPIC, Interface::Reader, append("a"))
        .await;
    assert!(
        matches!(read, Err(Error::Reject(_))),
        "on its reader: {read:?}"
    );
    assert!(reader.range::<Note>(None, 10).await?.is_empty());
    Ok(())
}
