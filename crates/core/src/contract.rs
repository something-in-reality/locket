//! The tests that every implementation of [`Log`] passes.

use std::pin::pin;

use serde::{Deserialize, Serialize};
use tokio::{io::AsyncReadExt as _, join};

use crate::{AppendError, Batch, Digest, Encoded, Event, Key, Log, Position, Record, publish};

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Stock(u32);

impl Record for Stock {
    const TYPE: &'static str = "stock@1";
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Name(String);

impl Record for Name {
    const TYPE: &'static str = "name@1";
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Photo(Digest);

impl Record for Photo {
    const TYPE: &'static str = "photo@1";
}

/// Tests the logs that `open` returns, each of which is empty.
///
/// # Panics
///
/// Panics if a log does not have the guarantees of [`Log`].
pub async fn test<L: Log>(open: impl AsyncFn() -> L) {
    order(open().await).await;
    conflict(open().await).await;
    blobs(open().await).await;
    sizes(open().await).await;
}

/// Creates a batch that sets the stock of each id.
fn batch(after: Position, stock: &[(&str, u32)]) -> Batch {
    let mut batch = Batch::after(after);
    for (id, quantity) in stock {
        batch.publish(id, Some(&Stock(*quantity)));
    }
    batch
}

fn stock(id: &str) -> Key {
    Stock::key(id)
}

/// Returns the id and the stock of each event.
fn values(events: &[Event]) -> Vec<(String, Option<u32>)> {
    let value = |event: &Event| event.decode::<Stock>().unwrap().map(|Stock(quantity)| quantity);
    events.iter().map(|event| (event.key.id(), value(event))).collect()
}

// r[log.order] r[log.retention]
async fn order(log: impl Log) {
    let empty = log.read(&[Key::ALL], None).await;
    assert_eq!(empty.events, []);

    // A read waits for the first event with one of its prefixes.
    let mut removal = batch(empty.position, &[("tea", 2)]);
    removal.publish::<Stock>("apple/red", None);
    let prefixes = [stock("apple"), stock("tea")];
    let (page, (other, first), last) = join!(
        log.read(&prefixes, Some(empty.position)),
        async {
            let other = log.append(batch(empty.position, &[("pear", 9)])).await;
            let apples = batch(empty.position, &[("apple/red", 1), ("apple/green", 3)]);
            (other, log.append(apples).await)
        },
        async {
            let first = log.read(&prefixes, Some(empty.position)).await;
            removal.after = first.position;
            log.append(removal).await
        },
    );
    let (other, first, last) = (other.unwrap(), first.unwrap(), last.unwrap());
    assert!(empty.position < other && other < first && first < last);
    let owned = |(id, value): (&str, _)| (id.to_owned(), value);
    let first_values = [("apple/green", Some(3)), ("apple/red", Some(1))].map(owned);
    assert!(values(&page.events).starts_with(&first_values));

    // Every event remains, and each reader sees the same ones.
    let all = log.read(&[Key::ALL], Some(empty.position)).await;
    let expected = [
        ("pear", Some(9)),
        ("apple/green", Some(3)),
        ("apple/red", Some(1)),
        ("apple/red", None),
        ("tea", Some(2)),
    ]
    .map(owned);
    assert_eq!((values(&all.events), all.position), (expected.to_vec(), last));
    assert!(all.events.is_sorted_by(|a, b| a.position < b.position));
    assert_eq!(all.events.last().unwrap().position, last);
    // The page can contain the events that follow the first ones.
    assert_eq!(page.events, all.events[1..=page.events.len()]);
    let rest = log.read(&prefixes, Some(first)).await;
    assert_eq!(rest.events, all.events[3..]);

    // The current events are those that no other supersedes. A prefix ends with a segment.
    let current = log.read(&[stock("apple"), stock("te"), stock("apple/green")], None).await;
    assert_eq!((&current.events[..], current.position), (&all.events[1..2], last));
}

// r[log.conflict]
async fn conflict(log: impl Log) {
    let start = log.read(&[], None).await.position;
    let sale = batch(start, &[("apple/red", 1), ("pear", 1)]);
    let sold = log.append(sale.clone()).await.unwrap();

    // Of two batches that are computed from the same position, the second conflicts as a whole if it
    // publishes or has read what the first published.
    let conflict = Err(AppendError::Conflict);
    assert_eq!(log.append(batch(start, &[("kiwi", 1), ("pear", 2)])).await, conflict);
    let mut read = batch(start, &[("kiwi", 1)]);
    read.reads.insert(stock("apple"));
    assert_eq!(log.append(read.clone()).await, conflict);
    assert_eq!(log.read(&[stock("kiwi")], None).await.events, []);

    read.reads = [stock("app"), stock("apple/red/small")].into();
    let kiwi = log.append(read).await.unwrap();
    let next = log.append(batch(sold, &[("pear", 0)])).await.unwrap();
    assert!(sold < kiwi && kiwi < next);

    // The same batch is answered by its position, also after later events. Another one with the same
    // contents conflicts.
    let equal = Batch { id: Batch::after(start).id, ..sale.clone() };
    assert_eq!(log.append(sale).await, Ok(sold));
    assert_eq!(log.append(equal).await, conflict);
    assert_eq!(log.read(&[Key::ALL], None).await.position, next);
}

// r[log.blobs]
async fn blobs(log: impl Log) {
    let contents = Vec::from_iter((0..100_000_u32).flat_map(u32::to_le_bytes));
    let digest = Digest::from(blake3::hash(&contents));
    let mut batch = Batch::after(log.read(&[], None).await.position);
    batch.publish("beach", Some(&Photo(digest)));

    assert!(log.load(digest, 0).await.is_none());
    assert_eq!(log.append(batch.clone()).await, Err(AppendError::MissingBlob(digest)));

    assert_eq!(log.store(&contents[..]).await.unwrap(), digest);
    for offset in [0, 1, 300_000, 400_000, 500_000] {
        let mut stored = Vec::new();
        let blob = log.load(digest, offset).await.unwrap();
        pin!(blob).read_to_end(&mut stored).await.unwrap();
        assert!(stored == contents[contents.len().min(offset.try_into().unwrap())..]);
    }
    log.append(batch).await.unwrap();
}

async fn sizes(log: impl Log) {
    let start = log.read(&[], None).await.position;
    let text = |id: &str, size: usize, batch: &mut Batch| {
        batch.events.insert(stock(id), Some(Encoded::new(&"x".repeat(size))));
    };
    let mut batch = Batch::after(start);
    text("a", 1 << 20, &mut batch);
    log.append(batch).await.unwrap();
    let mut batch = Batch::after(start);
    text("b", (1 << 20) + (4 << 10), &mut batch);
    assert_eq!(log.append(batch).await, Err(AppendError::TooLarge(stock("b"))));
    let mut many = Batch::after(start);
    for id in 0..9 {
        text(&format!("c/{id}"), 1_000_000, &mut many);
    }
    assert_eq!(log.append(many).await, Err(AppendError::TooLarge(stock("c/8"))));
    let position = log.read(&[], None).await.position;
    let large = Name("x".repeat(2 << 20));
    publish(&log, "", [("a".to_owned(), large)].into()).await;
    assert_eq!(log.read(&[], None).await.position, position);
}
