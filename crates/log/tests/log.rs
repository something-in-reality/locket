//! The guarantees of the trait [`locket_core::Log`].

#![expect(clippy::unwrap_used, reason = "a test panics if it fails")]

use std::collections::BTreeMap;

use locket_core::{Author, Connected, Event, FailedUnit, Key, Log, contract, publish};
use locket_log::{Store, storage};

async fn open(url: &str) -> Store {
    Store::open(storage(url, None).unwrap()).await.unwrap()
}

#[tokio::test]
async fn memory() {
    contract::test(async || open("memory:///").await.log(Author::Locket).ordered()).await;
    contract::test(async || open("memory:///").await.log(Author::Locket)).await;
}

#[tokio::test]
async fn directory() {
    let parent = tempfile::tempdir().unwrap();
    contract::test(async || {
        let directory = tempfile::tempdir_in(&parent).unwrap().keep();
        open(&format!("file://{}", directory.display())).await.log(Author::Locket)
    })
    .await;
}

#[tokio::test]
async fn published_values_replace_those_below_the_prefix() {
    let log = open("memory:///").await.log(Author::Host("server".parse().unwrap())).ordered();
    let failed = |id: &str, reason: &str| (id.to_owned(), FailedUnit { reason: reason.into() });
    let values = async || {
        let events = log.read(&[Key::ALL], None).await.events;
        let value = |event: &Event| (event.key.id().to_owned(), event.position);
        events.iter().map(value).collect::<BTreeMap<_, _>>()
    };
    publish(&log, "other", [failed("other/a", "1")].into()).await;
    publish(&log, "server", [failed("server/a", "1"), failed("server/b", "1")].into()).await;
    let before = values().await;

    publish(&log, "server", [failed("server/a", "1"), failed("server/c", "1")].into()).await;
    let after = values().await;
    assert_eq!(after.keys().collect::<Vec<_>>(), ["other/a", "server/a", "server/c"]);
    assert_eq!(before["server/a"], after["server/a"]);

    publish(&log, "server", [failed("server/a", "2"), failed("server/c", "1")].into()).await;
    assert!(values().await["server/a"] > after["server/a"]);
    publish::<Connected>(&log, "", BTreeMap::new()).await;
    assert_eq!(values().await.len(), 3);
}
