//! The log: one total order of events, held by a majority of the `log` hosts, each stamped with
//! its author and the log's time, read as one subscription and kept as its topic's retention says.

use std::assert_matches;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use futures::StreamExt as _;
use locket_test::{Consent, EPOCH, LOCKET, Sim, seeds};
use log::{Item, Offset, Put, When};
use schema::declaration::{Grants, Signed, Use};
use schema::kernel::{Diagnostic, Status};
use schema::test::{CLOUD, GUEST};
use schema::{Event as _, Name, Principal, Retention, TopicName};

/// A locket of three `log` hosts: `guest`, which builds, `cloud` and `store`.
const LOGS: &str = r#"
[locket]
name = "test"

[hosts.guest]
platform = "aarch64-linux"
roles = ["builder", "log"]
modules = ["base"]
users = []

[hosts.cloud]
platform = "aarch64-linux"
roles = ["log", "object"]
modules = ["base"]
users = []

[hosts.store]
platform = "aarch64-linux"
roles = ["log"]
modules = ["base"]
users = []
"#;

/// The third `log` host of [`LOGS`].
const STORE: Name = Name::from_static("store");

/// A topic the declaration states no retention for and grants no component: the operator's,
/// who is granted every topic.
const NOTES: TopicName = TopicName::from_static("test:notes@1");

/// A second topic as [`NOTES`].
const OTHER: TopicName = TopicName::from_static("test:other@1");

/// Starts the canonical locket with no component of the release: `log` is native.
async fn logged() -> Sim {
    Sim::builder(LOCKET).release(&[]).start().await
}

#[tokio::test(start_paused = true)]
async fn every_acknowledged_append_is_held_once_in_order() {
    for seed in seeds() {
        let sim = Sim::builder(LOGS).seed(seed).release(&[]).start().await;
        let ledger = sim.ledger();
        let faults = sim.faults(&[GUEST, CLOUD, STORE]);
        tokio::time::sleep(Duration::from_secs(60)).await;
        faults.end().await;
        sim.held(ledger).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_log_host_lost_loses_nothing() {
    for seed in seeds() {
        let sim = Sim::builder(LOGS).seed(seed).release(&[]).start().await;
        let ledger = sim.ledger();
        tokio::time::sleep(Duration::from_secs(10)).await;
        sim.lose(&STORE).await;
        sim.deploy(Consent::Yes).await;
        tokio::time::sleep(Duration::from_secs(30)).await;
        sim.stop(&GUEST).await;
        sim.held(ledger).await;
    }
}

#[tokio::test(start_paused = true)]
async fn every_host_reads_one_order() {
    for seed in seeds() {
        let sim = Sim::builder(LOGS).seed(seed).release(&[]).start().await;
        let ledger = sim.ledger();
        let faults = sim.faults(&[GUEST, CLOUD, STORE]);
        tokio::time::sleep(Duration::from_secs(30)).await;
        faults.end().await;
        drop(ledger);
        tokio::time::sleep(Duration::from_secs(10)).await;
        let mut orders = Vec::new();
        for host in [GUEST, CLOUD, STORE] {
            let log = sim.kernel(&host).log().clone();
            let mut items = Box::pin(log.subscribe(&Diagnostic::TOPIC, Offset::default()));
            let mut order = Vec::new();
            while let Some(Item::Record(record)) = items.next().await.transpose().expect("read") {
                order.push((record.offset, record.key));
            }
            orders.push(order);
        }
        assert_eq!(orders[1], orders[0]);
        assert_eq!(orders[2], orders[0]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_read_sees_every_acknowledged_append() {
    for seed in seeds() {
        let sim = Sim::builder(LOGS).seed(seed).release(&[]).start().await;
        for (a, b) in [(GUEST, CLOUD), (CLOUD, STORE), (STORE, GUEST)] {
            let line = Diagnostic {
                host: a.clone(),
                component: Name::from_static("kernel"),
                line: b.to_string(),
            };
            let appended = sim
                .kernel(&a)
                .log()
                .topic::<Diagnostic>()
                .publish(&line)
                .await;
            let offset = appended.expect("acknowledged");
            let newest = sim.kernel(&b).log().topic::<Diagnostic>().newest().await;
            let newest = newest
                .expect("the log answers")
                .map(|record| (record.offset, record.value));
            assert_eq!(newest, Some((offset, Some(line))));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_conditional_append_holds_only_while_its_key_is_unchanged() {
    let sim = logged().await;
    let log = sim.log_as(&Principal::Operator);
    let put = Put {
        topic: NOTES,
        key: "a".to_owned(),
        value: Some(vec![1]),
        when: None,
    };
    let read = log.append(vec![put.clone()]).await.expect("appended").start;
    let newer = log.append(vec![put.clone()]).await.expect("appended").start;
    let stale = log.append(vec![put.when(When::At(read))]).await;
    assert_matches!(stale, Err(log::Error::Conflict { index: 0, newest: Some(newest) }) if newest == newer);
}

#[tokio::test(start_paused = true)]
async fn a_batch_is_appended_whole_or_not_at_all() {
    let sim = logged().await;
    let log = sim.log_as(&Principal::Operator);
    let a = Put {
        topic: NOTES,
        key: "a".to_owned(),
        value: Some(vec![1]),
        when: None,
    };
    let b = Put {
        key: "b".to_owned(),
        ..a.clone()
    };
    log.append(vec![b.clone()]).await.expect("appended");
    let before = sim.records(&NOTES).await;
    let batch = log.append(vec![a, b.when(When::Absent)]).await;
    assert_matches!(batch, Err(log::Error::Conflict { index: 1, .. }));
    assert_eq!(sim.records(&NOTES).await, before);
}

#[tokio::test(start_paused = true)]
async fn a_topic_is_used_only_as_granted() {
    let sim = logged().await;
    let topics = BTreeMap::from([(NOTES, BTreeSet::from([Use::Read]))]);
    let grants = Grants {
        topics,
        ..Grants::default()
    };
    let reader = sim
        .place("reader", "web", &[CLOUD], grants, BTreeMap::new())
        .await;
    let author = Principal::Component(reader);
    let log = sim.log_as(&author);
    let put = Put {
        topic: NOTES,
        key: "a".to_owned(),
        value: Some(vec![1]),
        when: None,
    };
    assert_matches!(log.get(&NOTES, "a").await, Ok(None));
    assert_matches!(
        log.append(vec![put]).await,
        Err(log::Error::PermissionDenied { author: denied, topic, how: Use::Produce })
            if denied == author && topic == NOTES
    );
    assert_matches!(
        log.get(&OTHER, "a").await,
        Err(log::Error::PermissionDenied { how: Use::Read, .. })
    );
}

#[tokio::test(start_paused = true)]
async fn a_keys_newest_event_is_its_value_and_a_removal_unbinds_it() {
    let sim = logged().await;
    let log = sim.log_as(&Principal::Operator);
    let one = Put {
        topic: NOTES,
        key: "a".to_owned(),
        value: Some(vec![1]),
        when: None,
    };
    let two = Put {
        value: Some(vec![2]),
        ..one.clone()
    };
    let removal = Put {
        value: None,
        ..one.clone()
    };
    log.append(vec![one, two]).await.expect("appended");
    let newest = log.get(&NOTES, "a").await.expect("the log answers");
    assert_eq!(newest.and_then(|record| record.value), Some(vec![2]));
    log.append(vec![removal]).await.expect("appended");
    let keys = log.keys(&NOTES, None, 8).await.expect("the log answers");
    assert_eq!(keys, Vec::<String>::new());
    let values: Vec<_> = sim
        .records(&NOTES)
        .await
        .into_iter()
        .map(|record| record.value)
        .collect();
    assert_eq!(values, [Some(vec![1]), Some(vec![2]), None]);
}

#[tokio::test(start_paused = true)]
async fn an_event_with_no_key_is_the_empty_keys() {
    let sim = logged().await;
    let log = sim.log_as(&Principal::Operator);
    let line = Diagnostic {
        host: CLOUD,
        component: Name::from_static("kernel"),
        line: "a line".to_owned(),
    };
    let offset = log
        .append(vec![Put::publish(&line)])
        .await
        .expect("appended")
        .start;
    let newest = log
        .get(&Diagnostic::TOPIC, "")
        .await
        .expect("the log answers");
    let newest = newest.map(|record| (record.offset, record.key, record.value));
    assert_eq!(
        newest,
        Some((offset, String::new(), Some(schema::encode(&line))))
    );
}

#[tokio::test(start_paused = true)]
async fn offsets_are_one_sequence_across_topics() {
    let sim = logged().await;
    let note = Put {
        topic: NOTES,
        key: "a".to_owned(),
        value: Some(vec![1]),
        when: None,
    };
    let other = Put {
        topic: OTHER,
        ..note.clone()
    };
    let log = sim.log_as(&Principal::Operator);
    let first = log
        .append(vec![note.clone(), other, note])
        .await
        .expect("appended")
        .start;
    let offsets = async |topic: &TopicName| {
        let records = sim.records(topic).await.into_iter();
        records.map(|record| record.offset).collect::<Vec<_>>()
    };
    assert_eq!(offsets(&NOTES).await, [first, first.next().next()]);
    assert_eq!(offsets(&OTHER).await, [first.next()]);
}

#[tokio::test(start_paused = true)]
async fn each_event_is_stamped_with_its_author_and_the_logs_time() {
    let sim = logged().await;
    let topics = BTreeMap::from([(NOTES, BTreeSet::from([Use::Produce]))]);
    let grants = Grants {
        topics,
        ..Grants::default()
    };
    let writer = sim
        .place("writer", "web", &[CLOUD], grants, BTreeMap::new())
        .await;
    let author = Principal::Component(writer);
    let put = Put {
        topic: NOTES,
        key: "a".to_owned(),
        value: Some(vec![1]),
        when: None,
    };
    sim.log_as(&author)
        .append(vec![put.clone()])
        .await
        .expect("appended");
    tokio::time::sleep(Duration::from_secs(60)).await;
    sim.log_as(&author)
        .append(vec![put])
        .await
        .expect("appended");
    let records = sim.records(&NOTES).await;
    let authors: Vec<_> = records.iter().map(|record| record.author.clone()).collect();
    assert_eq!(authors, [author.clone(), author]);
    let (first, second) = (records[0].time, records[1].time);
    assert!(u128::from(first) >= EPOCH.as_millis(), "{first}");
    assert!(
        (60_000..61_000).contains(&(second - first)),
        "{first} then {second}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_subscription_yields_held_events_then_live_then_appends() {
    let sim = logged().await;
    let log = sim.log_as(&Principal::Operator);
    let put = Put {
        topic: NOTES,
        key: "a".to_owned(),
        value: Some(vec![1]),
        when: None,
    };
    let held = log
        .append(vec![put.clone(), put.clone()])
        .await
        .expect("appended");
    let offset = |item: Option<log::Result<Item>>| match item.expect("an item").expect("an event") {
        Item::Record(record) => Some(record.offset),
        Item::Live => None,
    };
    let mut items = Box::pin(log.subscribe(&NOTES, Offset::default()));
    let read = [
        offset(items.next().await),
        offset(items.next().await),
        offset(items.next().await),
    ];
    assert_eq!(read, [Some(held.start), Some(held.start.next()), None]);
    let appended = log.append(vec![put]).await.expect("appended").start;
    assert_eq!(offset(items.next().await), Some(appended));
}

#[tokio::test(start_paused = true)]
async fn a_table_is_the_fold_of_its_topic() {
    let sim = logged().await;
    let log = sim.log_as(&Principal::Operator);
    let puts = [
        ("a", Some("one")),
        ("b", Some("one")),
        ("a", Some("two")),
        ("b", None),
        ("c", Some("three")),
    ];
    let puts = puts.map(|(key, value)| Put {
        topic: NOTES,
        key: key.to_owned(),
        value: value.map(schema::encode),
        when: None,
    });
    log.append(puts.to_vec()).await.expect("appended");
    let table = log.table::<String>(&NOTES).await.expect("the log answers");
    let table = table.borrow();
    let rows: Vec<_> = table
        .iter()
        .map(|(key, record)| (key, record.value.as_deref()))
        .collect();
    assert_eq!(rows, [("a", Some("two")), ("c", Some("three"))]);
}

#[tokio::test(start_paused = true)]
async fn a_compacted_topic_keeps_the_newest_of_each_key() {
    let sim = logged().await;
    sim.declare(|declaration| {
        declaration.topics.insert(NOTES, Retention::Compact);
    })
    .await;
    let log = sim.log_as(&Principal::Operator);
    for (key, value) in [("a", 1), ("b", 1), ("a", 2), ("b", 2)] {
        let put = Put {
            topic: NOTES,
            key: key.to_owned(),
            value: Some(vec![value]),
            when: None,
        };
        log.append(vec![put]).await.expect("appended");
    }
    tokio::time::sleep(Duration::from_secs(10)).await;
    let records = sim.records(&NOTES).await.into_iter();
    let kept: Vec<_> = records.map(|record| (record.key, record.value)).collect();
    assert_eq!(
        kept,
        [
            ("a".to_owned(), Some(vec![2])),
            ("b".to_owned(), Some(vec![2]))
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_period_topic_drops_events_older_than_its_period() {
    let sim = logged().await;
    sim.declare(|declaration| {
        declaration.topics.insert(NOTES, Retention::Period(60));
    })
    .await;
    let log = sim.log_as(&Principal::Operator);
    let old = Put {
        topic: NOTES,
        key: "old".to_owned(),
        value: Some(vec![1]),
        when: None,
    };
    log.append(vec![old]).await.expect("appended");
    tokio::time::sleep(Duration::from_secs(180)).await;
    let new = Put {
        topic: NOTES,
        key: "new".to_owned(),
        value: Some(vec![1]),
        when: None,
    };
    log.append(vec![new]).await.expect("appended");
    let keys: Vec<_> = sim
        .records(&NOTES)
        .await
        .into_iter()
        .map(|record| record.key)
        .collect();
    assert_eq!(keys, ["new"]);
}

#[tokio::test(start_paused = true)]
async fn a_forever_topic_keeps_every_event() {
    let sim = logged().await;
    let mut signed = vec![sim.sign(&sim.declaration())];
    for _ in 0..3 {
        sim.declare(|_| ()).await;
        signed.push(sim.sign(&sim.declaration()));
    }
    assert_eq!(sim.events::<Signed>().await, signed);
}

#[tokio::test(start_paused = true)]
async fn only_the_first_declaration_begins_a_log() {
    for seed in seeds() {
        let sim = Sim::builder(LOGS).seed(seed).undeclared().start().await;
        let status = sim.kernel(&GUEST).log().topic::<Status>();
        assert_matches!(status.get(&GUEST).await, Err(log::Error::Unavailable(_)));
        sim.deploy(Consent::Yes).await;
        assert_matches!(status.get(&GUEST).await, Ok(Some(_)));
    }
}

#[tokio::test(start_paused = true)]
async fn list_keys_pages_every_key_once() {
    let sim = logged().await;
    let log = sim.log_as(&Principal::Operator);
    let puts = ["a", "b", "c", "d", "e"].map(|key| Put {
        topic: NOTES,
        key: key.to_owned(),
        value: Some(vec![1]),
        when: None,
    });
    log.append(puts.to_vec()).await.expect("appended");
    let mut pages = Vec::new();
    for after in [None, Some("b"), Some("d")] {
        pages.push(log.keys(&NOTES, after, 2).await.expect("the log answers"));
    }
    assert_eq!(pages, [vec!["a", "b"], vec!["c", "d"], vec!["e"]]);
}
