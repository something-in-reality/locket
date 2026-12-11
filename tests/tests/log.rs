//! The log: one total order of events, held by a majority of the `log` hosts, each stamped with
//! its author and the log's time, read as one subscription and kept as its topic's retention says.

use std::assert_matches;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use futures::StreamExt as _;
use locket_test::guests::locket::keyvalue::store::{self, KeyResponse};
use locket_test::guests::test::probe::probe::{
    Get, Increment, Keys, Set, Swap, Told, Unswapped, Watched,
};
use locket_test::{Consent, EPOCH, LOCKET, Sim, seeds};
use log::{Put, Start, When};
use schema::declaration::{Component, Grants, Signed, Use};
use schema::kernel::{Diagnostic, State, Status};
use schema::log::{Item, Table};
use schema::test::{CLOUD, GUEST};
use schema::{Event as _, Name, Placement, Principal, Retention, TopicName};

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

/// The time a log's hosts take to converge on a declaration's membership and elect a leader: a
/// bound well past openraft's election timeout.
const ELECTED: Duration = Duration::from_secs(30);

/// The value of each key a burst of sets ends at.
const NEWEST: u8 = 15;

/// The writers that increment one key at once.
const WRITERS: usize = 16;

/// The keys a bucket lists: more than one page of `locket:keyvalue`'s `list-keys`, `log`'s 256.
const KEYS: usize = 300;

/// The most bytes of an event's value, as `locket:log` states it: 1 MiB.
const VALUE: usize = 1 << 20;

/// The appends a fold is resumed among, one each [`BETWEEN`].
const APPENDS: u64 = 8;

/// The time between two appends of a fold resumed: half the period of the topic that keeps one,
/// so some expire before the fold resumes.
const BETWEEN: Duration = Duration::from_secs(30);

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
            let mut items = log.subscription(&Diagnostic::TOPIC, None, Start::All);
            let mut order = Vec::new();
            while let Some(Item::Event(record)) = items.next().await.transpose().expect("read") {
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
async fn a_conflict_names_the_keys_newest_offset() {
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
        .place(
            "reader",
            Component {
                grants,
                ..sim.guest("probe", &[CLOUD])
            },
        )
        .await;
    let set = Set {
        topic: NOTES.to_string(),
        key: "a".to_owned(),
        value: vec![1],
    };
    let set = sim.call(&reader, set).await;
    assert_eq!(set, Ok(Err(store::Error::AccessDenied)));
    let author = Principal::Component(reader);
    let put = Put {
        topic: NOTES,
        key: "a".to_owned(),
        value: Some(vec![1]),
        when: None,
    };
    assert_matches!(
        sim.log_as(&author).append(vec![put]).await,
        Err(log::Error::PermissionDenied { author: denied, topic, how: Use::Produce })
            if denied == author && topic == NOTES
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
    let newest = log.get(&NOTES, "a").await.expect("the log answers");
    assert_eq!(newest.map(|record| record.value), Some(None));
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
        .place(
            "writer",
            Component {
                grants,
                ..sim.guest("web", &[CLOUD])
            },
        )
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
async fn a_subscription_yields_the_topic_as_it_stood_then_a_bookmark_then_each_batch() {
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
    let mut items = log.subscription(&NOTES, None, Start::All);
    let mut offset = async || match items.next().await.expect("an item").expect("admitted") {
        Item::Event(record) => Ok(record.offset),
        Item::Bookmark(offset) => Err(offset >= held.end),
    };
    let stood = [offset().await, offset().await, offset().await];
    assert_eq!(stood, [Ok(held.start), Ok(held.start.next()), Err(true)]);
    let appended = log.append(vec![put]).await.expect("appended").start;
    assert_eq!([offset().await, offset().await], [Ok(appended), Err(true)]);
}

#[tokio::test(start_paused = true)]
async fn a_newest_subscription_never_yields_an_event_its_batch_replaces() {
    let sim = logged().await;
    let log = sim.log_as(&Principal::Operator);
    let put = |key: &str, value| Put {
        topic: NOTES,
        key: key.to_owned(),
        value: Some(vec![value]),
        when: None,
    };
    let held = vec![put("a", 1), put("b", 1), put("a", 2)];
    log.append(held).await.expect("appended");
    let mut items = log.subscription(&NOTES, None, Start::Newest);
    let mut value = async || match items.next().await.expect("an item").expect("admitted") {
        Item::Event(record) => Some((record.key, record.value)),
        Item::Bookmark(_) => None,
    };
    let event = |key: &str, value| Some((key.to_owned(), Some(vec![value])));
    let stood = [value().await, value().await, value().await];
    assert_eq!(stood, [event("b", 1), event("a", 2), None]);
    let batch = vec![put("a", 3), put("c", 1), put("a", 4)];
    log.append(batch).await.expect("appended");
    let batch = [value().await, value().await, value().await];
    assert_eq!(batch, [event("c", 1), event("a", 4), None]);
}

#[tokio::test(start_paused = true)]
async fn a_fold_resumed_after_any_offset_equals_the_fold_from_the_start() {
    for seed in seeds() {
        for keep in [Retention::Forever, Retention::Period(60), Retention::Compact] {
            let sim = Sim::builder(LOCKET).seed(seed).release(&[]).start().await;
            sim.declare(|declaration| {
                declaration.topics.insert(NOTES, keep);
            })
            .await;
            let grants = Grants {
                topics: BTreeMap::from([(NOTES, BTreeSet::from([Use::Read]))]),
                ..Grants::default()
            };
            let reader = Component {
                grants,
                ..sim.guest("probe", &[GUEST])
            };
            let reader = Principal::Component(sim.place("reader", reader).await);
            let log = sim.log_as(&Principal::Operator);
            let mut resumed = sim.log_as(&reader).subscription(&NOTES, None, Start::Newest);
            let (mut folded, mut newest) = (Table::<u8>::default(), None);
            for append in 0..=APPENDS {
                if append == seed % APPENDS {
                    if let Some(newest) = newest {
                        resumed.reach(&mut folded, newest).await.expect("admitted");
                    }
                    sim.partition(&GUEST, &CLOUD);
                }
                let put = Put {
                    topic: NOTES,
                    key: ["a", "b", "c"][usize::try_from(append % 3).expect("small")].to_owned(),
                    value: (append % 4 != 3).then(|| vec![u8::try_from(append).expect("small")]),
                    when: None,
                };
                newest = Some(log.append(vec![put]).await.expect("appended").start);
                tokio::time::sleep(BETWEEN).await;
            }
            sim.heal(&GUEST, &CLOUD);
            let newest = newest.expect("appended");
            resumed.reach(&mut folded, newest).await.expect("admitted");
            let mut whole = Table::<u8>::default();
            let mut fresh = log.subscription(&NOTES, None, Start::Newest);
            fresh.reach(&mut whole, newest).await.expect("admitted");
            let rows = |table: &Table<u8>| -> Vec<_> {
                let rows = table.iter();
                rows.map(|(key, record)| (key.to_owned(), record.clone())).collect()
            };
            assert_eq!(rows(&folded), rows(&whole), "{keep:?} under seed {seed}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_subscription_outlasts_the_loss_of_a_log_host_without_a_repeat() {
    for seed in seeds() {
        let sim = Sim::builder(LOGS).seed(seed).release(&[]).start().await;
        let log = sim.log_as(&Principal::Operator);
        let mut items = log.subscription(&Diagnostic::TOPIC, None, Start::All);
        let mut read = Vec::new();
        for (lost, writer) in [(GUEST, CLOUD), (CLOUD, STORE), (STORE, GUEST)] {
            sim.stop(&lost).await;
            tokio::time::sleep(ELECTED).await;
            let line = Diagnostic {
                host: writer.clone(),
                component: Name::from_static("kernel"),
                line: lost.to_string(),
            };
            let lines = sim.kernel(&writer).log().topic::<Diagnostic>();
            let appended = lines.publish(&line).await.expect("acknowledged");
            while read.last() != Some(&appended) {
                let item = items.next().await.expect("an item").expect("admitted");
                if let Item::Event(record) = item {
                    read.push(record.offset);
                }
            }
            sim.start(&lost).await;
            tokio::time::sleep(ELECTED).await;
        }
        let held = sim.records(&Diagnostic::TOPIC).await.into_iter();
        assert_eq!(read, held.map(|record| record.offset).collect::<Vec<_>>());
    }
}

#[tokio::test(start_paused = true)]
async fn a_subscription_ends_rejected_once_its_grant_is_withdrawn() {
    let sim = logged().await;
    let grants = Grants {
        topics: BTreeMap::from([(NOTES, BTreeSet::from([Use::Read]))]),
        ..Grants::default()
    };
    let reader = Component {
        grants,
        ..sim.guest("probe", &[CLOUD])
    };
    let reader = Principal::Component(sim.place("reader", reader).await);
    let mut items = sim.log_as(&reader).subscription(&NOTES, None, Start::All);
    assert_matches!(items.next().await, Some(Ok(Item::Bookmark(_))));
    sim.declare(|declaration| {
        let reader = declaration.components.get_mut("reader");
        reader.expect("placed").grants.topics.clear();
    })
    .await;
    assert_matches!(
        items.next().await,
        Some(Err(log::Error::PermissionDenied { author, topic, how: Use::Read }))
            if author == reader && topic == NOTES
    );
    assert_matches!(items.next().await, None);
}

#[tokio::test(start_paused = true)]
async fn an_append_is_folded_once_the_table_reaches_its_offset() {
    let sim = logged().await;
    let log = sim.log_as(&Principal::Operator);
    let mut notes = log.subscription(&NOTES, None, Start::Newest);
    let mut table = Table::<u8>::default();
    let put = Put {
        topic: NOTES,
        key: "a".to_owned(),
        value: Some(vec![7]),
        when: None,
    };
    let appended = log.append(vec![put]).await.expect("appended").start;
    notes.reach(&mut table, appended).await.expect("admitted");
    let folded = table.get("a").map(|record| (record.offset, record.value));
    assert_eq!(folded, Some((appended, Some(7))));
}

#[tokio::test(start_paused = true)]
async fn a_value_past_its_limit_is_rejected() {
    let sim = logged().await;
    let log = sim.log_as(&Principal::Operator);
    let put = |bytes| Put {
        topic: NOTES,
        key: "a".to_owned(),
        value: Some(vec![0; bytes]),
        when: None,
    };
    assert_matches!(log.append(vec![put(VALUE)]).await, Ok(_));
    assert_matches!(
        log.append(vec![put(VALUE + 1)]).await,
        Err(log::Error::Rejected(_))
    );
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
    let records = sim.records(&NOTES).await.into_iter();
    let kept: Vec<_> = records.map(|record| (record.key, record.value)).collect();
    assert_eq!(
        kept,
        [("old".to_owned(), None), ("new".to_owned(), Some(vec![1]))]
    );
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
async fn the_log_hosts_are_the_declarations_log_hosts() {
    for seed in seeds() {
        let sim = Sim::builder(LOGS).seed(seed).release(&[]).start().await;
        let line = Diagnostic {
            host: CLOUD,
            component: Name::from_static("kernel"),
            line: String::new(),
        };
        sim.declare(|declaration| declaration.logs = vec![GUEST, CLOUD])
            .await;
        tokio::time::sleep(ELECTED).await;
        sim.stop(&GUEST).await;
        tokio::time::sleep(ELECTED).await;
        let cloud = sim.kernel(&CLOUD).log().topic::<Diagnostic>();
        assert_matches!(cloud.publish(&line).await, Err(log::Error::Unavailable(_)));
        sim.start(&GUEST).await;
        sim.declare(|declaration| declaration.logs = vec![GUEST, CLOUD, STORE])
            .await;
        tokio::time::sleep(ELECTED).await;
        sim.stop(&GUEST).await;
        tokio::time::sleep(ELECTED).await;
        assert_matches!(cloud.publish(&line).await, Ok(_));
    }
}

#[tokio::test(start_paused = true)]
async fn a_watcher_is_told_each_keys_newest_and_never_a_replaced_one() {
    let sim = logged().await;
    let topics = BTreeMap::from([(NOTES, BTreeSet::from([Use::Watch]))]);
    let grants = Grants {
        topics,
        ..Grants::default()
    };
    let watcher = sim
        .place(
            "watcher",
            Component {
                grants,
                ..sim.guest("probe", &[CLOUD])
            },
        )
        .await;
    let log = sim.log_as(&Principal::Operator);
    for value in 0..=NEWEST {
        for key in ["a", "b"] {
            let put = Put {
                topic: NOTES,
                key: key.to_owned(),
                value: Some(vec![value]),
                when: None,
            };
            log.append(vec![put]).await.expect("appended");
        }
    }
    let newest = |key: &str| Told::Set((key.to_owned(), vec![NEWEST]));
    let told = sim.until(async || {
        let told = sim.call(&watcher, Watched).await.ok()?;
        (told.contains(&newest("a")) && told.contains(&newest("b"))).then_some(told)
    });
    let told = told.await;
    for key in ["a", "b"] {
        let values: Vec<u8> = told
            .iter()
            .filter_map(|told| match told {
                Told::Set((told, value)) if told == key => value.first().copied(),
                _ => None,
            })
            .collect();
        assert!(values.is_sorted_by(|a, b| a < b), "{key}: {values:?}");
        assert_eq!(values.last(), Some(&NEWEST));
    }
}

#[tokio::test(start_paused = true)]
async fn a_watcher_is_told_a_removal_as_on_delete() {
    let sim = logged().await;
    let topics = BTreeMap::from([(NOTES, BTreeSet::from([Use::Watch]))]);
    let grants = Grants {
        topics,
        ..Grants::default()
    };
    let watcher = sim
        .place(
            "watcher",
            Component {
                grants,
                ..sim.guest("probe", &[CLOUD])
            },
        )
        .await;
    let log = sim.log_as(&Principal::Operator);
    for value in [Some(vec![1]), None] {
        let put = Put {
            topic: NOTES,
            key: "a".to_owned(),
            value,
            when: None,
        };
        log.append(vec![put]).await.expect("appended");
    }
    let removed = Told::Delete("a".to_owned());
    let told = sim.until(async || {
        let told = sim.call(&watcher, Watched).await.ok()?;
        told.contains(&removed).then_some(told)
    });
    assert_eq!(told.await.last(), Some(&removed));
}

#[tokio::test(start_paused = true)]
async fn a_swap_holds_only_while_its_cas_is_newest() {
    let sim = logged().await;
    let topics = BTreeMap::from([(NOTES, BTreeSet::from([Use::Read, Use::Produce]))]);
    let grants = Grants {
        topics,
        ..Grants::default()
    };
    let probe = sim
        .place(
            "probe",
            Component {
                grants,
                ..sim.guest("probe", &[CLOUD])
            },
        )
        .await;
    let swap = |between| Swap {
        topic: NOTES.to_string(),
        key: "a".to_owned(),
        value: vec![2],
        between,
    };
    let stale = sim.call(&probe, swap(Some(vec![1]))).await;
    assert_eq!(stale, Ok(Err(Unswapped::CasFailed(Some(vec![1])))));
    assert_eq!(sim.call(&probe, swap(None)).await, Ok(Ok(())));
    let get = Get {
        topic: NOTES.to_string(),
        key: "a".to_owned(),
    };
    assert_eq!(sim.call(&probe, get).await, Ok(Ok(Some(vec![2]))));
}

#[tokio::test(start_paused = true)]
async fn increment_is_atomic_under_concurrent_writers() {
    let sim = logged().await;
    let topics = BTreeMap::from([(NOTES, BTreeSet::from([Use::Read, Use::Produce]))]);
    let grants = Grants {
        topics,
        ..Grants::default()
    };
    let probes = [CLOUD, GUEST].map(|host| Placement {
        component: Name::from_static("counter"),
        host,
    });
    sim.place(
        "counter",
        Component {
            grants,
            ..sim.guest("probe", &[CLOUD, GUEST])
        },
    )
    .await;
    sim.state(&probes[1], |state| *state == State::Running)
        .await;
    let increments = (0..WRITERS).map(|writer| {
        let increment = Increment {
            topic: NOTES.to_string(),
            key: "a".to_owned(),
            delta: 1,
        };
        sim.call(&probes[writer % probes.len()], increment)
    });
    let sums = futures::future::join_all(increments).await.into_iter();
    let mut sums: Vec<i64> = sums
        .map(|sum| sum.expect("answered").expect("incremented"))
        .collect();
    sums.sort_unstable();
    let each = 1..=i64::try_from(WRITERS).expect("few");
    assert_eq!(sums, each.collect::<Vec<_>>());
}

#[tokio::test(start_paused = true)]
async fn list_keys_pages_every_key_once() {
    let sim = logged().await;
    let topics = BTreeMap::from([(NOTES, BTreeSet::from([Use::Read]))]);
    let grants = Grants {
        topics,
        ..Grants::default()
    };
    let probe = sim
        .place(
            "probe",
            Component {
                grants,
                ..sim.guest("probe", &[CLOUD])
            },
        )
        .await;
    let keys: Vec<String> = (0..KEYS).map(|key| format!("{key:04}")).collect();
    let puts = keys.iter().map(|key| Put {
        topic: NOTES,
        key: key.clone(),
        value: Some(vec![1]),
        when: None,
    });
    let log = sim.log_as(&Principal::Operator);
    log.append(puts.collect()).await.expect("appended");
    let (mut listed, mut cursor) = (Vec::new(), None);
    loop {
        let page = Keys {
            topic: NOTES.to_string(),
            cursor,
        };
        let page = sim.call(&probe, page).await.expect("answered");
        let KeyResponse { keys, cursor: next } = page.expect("listed");
        listed.extend(keys);
        cursor = next;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(listed, keys);
}

#[tokio::test(start_paused = true)]
async fn the_logs_protocol_is_admitted_from_members_alone() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).release(&[]).start().await;
        let member = sim.kernel(&GUEST).log().topic::<Status>();
        assert_matches!(member.get(&GUEST).await, Ok(_));
        let stranger = sim.stranger().await;
        let stranger = stranger.log().topic::<Status>();
        assert_matches!(stranger.get(&GUEST).await, Err(log::Error::Unavailable(_)));
    }
}
