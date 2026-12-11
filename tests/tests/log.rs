//! The log: one total order of events, held by a majority of the `log` hosts, each stamped with
//! its author and the log's time, read as one subscription and kept as its topic's retention says.

use std::assert_matches;
use std::collections::BTreeMap;
use std::time::Duration;

use futures::StreamExt as _;
use locket_test::guests::test::probe::probe::Append;
use locket_test::{EPOCH, LOCKET, Sim, Verb, seeds};
use log::{Put, Start, When};
use schema::certificate::{Certificate, Order, OrderStage};
use schema::declaration::{Component, Grants, Mode, Signed};
use schema::kernel::{Diagnostic, Status};
use schema::log::{Conflict, Item, Log as _, Subscription, Table};
use schema::nix::{Build, BuildError, BuildStage, Stage, Switch, SwitchError};
use schema::test::{CLOUD, GUEST, HOSTNAME};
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

/// The most bytes of an event's value, as `locket:log` states it: 1 MiB.
const VALUE: usize = 1 << 20;

/// The appends a fold is resumed among, one each [`BETWEEN`].
const APPENDS: u64 = 8;

/// The time between two appends of a fold resumed: half the period of the topic that keeps one,
/// so some expire before the fold resumes.
const BETWEEN: Duration = Duration::from_secs(30);

/// Starts the canonical locket.
async fn logged() -> Sim {
    Sim::builder(LOCKET).start().await
}

#[tokio::test(start_paused = true)]
async fn every_acknowledged_append_is_held_once_in_order() {
    for seed in seeds() {
        let sim = Sim::builder(LOGS).seed(seed).start().await;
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
        let sim = Sim::builder(LOGS).seed(seed).start().await;
        let ledger = sim.ledger();
        tokio::time::sleep(Duration::from_secs(10)).await;
        sim.lose(&STORE).await;
        sim.run(Verb::Deploy {
            locket: None,
            yes: true,
        })
        .await;
        tokio::time::sleep(Duration::from_secs(30)).await;
        sim.stop(&GUEST).await;
        sim.held(ledger).await;
    }
}

#[tokio::test(start_paused = true)]
async fn every_host_reads_one_order() {
    for seed in seeds() {
        let sim = Sim::builder(LOGS).seed(seed).start().await;
        let ledger = sim.ledger();
        let faults = sim.faults(&[GUEST, CLOUD, STORE]);
        tokio::time::sleep(Duration::from_secs(30)).await;
        faults.end().await;
        drop(ledger);
        tokio::time::sleep(Duration::from_secs(10)).await;
        let mut orders = Vec::new();
        for host in [GUEST, CLOUD, STORE] {
            let log = sim.kernel(&host).log().clone();
            let items = log.subscribe(&Diagnostic::TOPIC, None, Start::All).await;
            let mut items = items.expect("admitted");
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
        let sim = Sim::builder(LOGS).seed(seed).start().await;
        for (a, b) in [(GUEST, CLOUD), (CLOUD, STORE), (STORE, GUEST)] {
            let line = Diagnostic {
                host: a.clone(),
                component: Name::from_static("kernel"),
                line: b.to_string(),
                lost: 0,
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
    let read = log
        .append(vec![put.clone()])
        .await
        .expect("appended")
        .expect("no conflict");
    let newer = log
        .append(vec![put.clone()])
        .await
        .expect("appended")
        .expect("no conflict");
    let stale = log.append(vec![put.when(When::At(read))]).await;
    assert_matches!(stale, Ok(Err(Conflict { index: 0, newest: Some(newest) })) if newest == newer);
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
    log.append(vec![b.clone()])
        .await
        .expect("appended")
        .expect("no conflict");
    let before = sim.records(&NOTES).await;
    let batch = log.append(vec![a, b.when(When::Absent)]).await;
    assert_matches!(batch, Ok(Err(Conflict { index: 1, .. })));
    assert_eq!(sim.records(&NOTES).await, before);
}

#[tokio::test(start_paused = true)]
async fn a_topic_is_read_and_written_only_as_granted() {
    let sim = logged().await;
    let mut placed = Vec::new();
    for (name, mode) in [
        ("reader", Some(Mode::Read)),
        ("writer", Some(Mode::Write)),
        ("neither", None),
    ] {
        let grants = Grants {
            topics: mode.map(|mode| (NOTES, mode)).into_iter().collect(),
            ..Grants::default()
        };
        let probe = Component {
            grants,
            ..sim.guest("probe", &[CLOUD])
        };
        placed.push(sim.place(name, probe).await);
    }
    for (probe, reads, writes) in [
        (&placed[0], true, false),
        (&placed[1], true, true),
        (&placed[2], false, false),
    ] {
        let name = &probe.component;
        let append = Append {
            topic: NOTES.to_string(),
            key: name.to_string(),
            value: vec![1],
        };
        let appended = sim.call(probe, append).await;
        assert_eq!(appended.is_ok(), writes, "{name}: {appended:?}");
        let author = Principal::Component(probe.clone());
        let log = sim.log_as(&author);
        let put = Put {
            topic: NOTES,
            key: "a".to_owned(),
            value: Some(vec![1]),
            when: None,
        };
        match log.append(vec![put]).await {
            Ok(_) => assert!(writes, "{name} wrote"),
            Err(log::Error::PermissionDenied {
                author: denied,
                topic,
                how,
            }) => {
                assert!(!writes, "{name} did not write");
                assert_eq!((denied, topic, how), (author.clone(), NOTES, Mode::Write));
            }
            Err(error) => panic!("{name}: {error}"),
        }
        match log.subscribe(&NOTES, None, Start::Newest).await {
            Ok(_) => assert!(reads, "{name} read"),
            Err(log::Error::PermissionDenied {
                author: denied,
                topic,
                how,
            }) => {
                assert!(!reads, "{name} did not read");
                assert_eq!((denied, topic, how), (author, NOTES, Mode::Read));
            }
            Err(error) => panic!("{name}: {error}"),
        }
    }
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
    log.append(vec![one, two])
        .await
        .expect("appended")
        .expect("no conflict");
    let newest = async || {
        let items = Subscription::new(&log, &NOTES, Some("a"), Start::Newest).await;
        let mut items = items.expect("admitted");
        let mut table = Table::<u8>::default();
        items.changed(&mut table).await.expect("admitted");
        table.get("a").map(|record| record.value)
    };
    assert_eq!(newest().await, Some(Some(2)));
    log.append(vec![removal])
        .await
        .expect("appended")
        .expect("no conflict");
    assert_eq!(newest().await, None);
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
        lost: 0,
    };
    let diagnostics = log.topic::<Diagnostic>();
    let offset = diagnostics.publish(&line).await.expect("appended");
    let newest = diagnostics.newest().await.expect("the log answers");
    let newest = newest.map(|record| (record.offset, record.key, record.value));
    assert_eq!(newest, Some((offset, String::new(), Some(line))));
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
        .expect("no conflict");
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
    let topics = BTreeMap::from([(NOTES, Mode::Write)]);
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
        .expect("appended")
        .expect("no conflict");
    tokio::time::sleep(Duration::from_secs(60)).await;
    sim.log_as(&author)
        .append(vec![put])
        .await
        .expect("appended")
        .expect("no conflict");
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
        .expect("appended")
        .expect("no conflict");
    let mut items = log
        .subscribe(&NOTES, None, Start::All)
        .await
        .expect("admitted");
    let mut offset = async || match items.next().await.expect("an item").expect("admitted") {
        Item::Event(record) => Ok(record.offset),
        Item::Bookmark(offset) => Err(offset >= held.next().next()),
    };
    let stood = [offset().await, offset().await, offset().await];
    assert_eq!(stood, [Ok(held), Ok(held.next()), Err(true)]);
    let appended = log
        .append(vec![put])
        .await
        .expect("appended")
        .expect("no conflict");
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
    log.append(held)
        .await
        .expect("appended")
        .expect("no conflict");
    let mut items = log
        .subscribe(&NOTES, None, Start::Newest)
        .await
        .expect("admitted");
    let mut value = async || match items.next().await.expect("an item").expect("admitted") {
        Item::Event(record) => Some((record.key, record.value)),
        Item::Bookmark(_) => None,
    };
    let event = |key: &str, value| Some((key.to_owned(), Some(vec![value])));
    let stood = [value().await, value().await, value().await];
    assert_eq!(stood, [event("b", 1), event("a", 2), None]);
    let batch = vec![put("a", 3), put("c", 1), put("a", 4)];
    log.append(batch)
        .await
        .expect("appended")
        .expect("no conflict");
    let batch = [value().await, value().await, value().await];
    assert_eq!(batch, [event("c", 1), event("a", 4), None]);
}

#[tokio::test(start_paused = true)]
async fn a_fold_resumed_after_any_offset_equals_the_fold_from_the_start() {
    for seed in seeds() {
        for keep in [
            Retention::Forever,
            Retention::Period(60),
            Retention::Compact,
        ] {
            let sim = Sim::builder(LOCKET).seed(seed).start().await;
            sim.declare(|declaration| {
                declaration.topics.insert(NOTES, keep);
            })
            .await;
            let grants = Grants {
                topics: BTreeMap::from([(NOTES, Mode::Read)]),
                ..Grants::default()
            };
            let reader = Component {
                grants,
                ..sim.guest("probe", &[GUEST])
            };
            let reader = Principal::Component(sim.place("reader", reader).await);
            let log = sim.log_as(&Principal::Operator);
            let reading = sim.log_as(&reader);
            let resumed = Subscription::new(&reading, &NOTES, None, Start::Newest).await;
            let mut resumed = resumed.expect("admitted");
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
                newest = Some(
                    log.append(vec![put])
                        .await
                        .expect("appended")
                        .expect("no conflict"),
                );
                tokio::time::sleep(BETWEEN).await;
            }
            sim.heal(&GUEST, &CLOUD);
            let newest = newest.expect("appended");
            resumed.reach(&mut folded, newest).await.expect("admitted");
            let mut whole = Table::<u8>::default();
            let fresh = Subscription::new(&log, &NOTES, None, Start::Newest).await;
            let mut fresh = fresh.expect("admitted");
            fresh.reach(&mut whole, newest).await.expect("admitted");
            let rows = |table: &Table<u8>| -> Vec<_> {
                let rows = table.iter();
                rows.map(|(key, record)| (key.to_owned(), record.clone()))
                    .collect()
            };
            assert_eq!(rows(&folded), rows(&whole), "{keep:?} under seed {seed}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_subscription_outlasts_the_loss_of_a_log_host_without_a_repeat() {
    for seed in seeds() {
        let sim = Sim::builder(LOGS).seed(seed).start().await;
        let log = sim.log_as(&Principal::Operator);
        let items = log.subscribe(&Diagnostic::TOPIC, None, Start::All).await;
        let mut items = items.expect("admitted");
        let mut read = Vec::new();
        for (lost, writer) in [(GUEST, CLOUD), (CLOUD, STORE), (STORE, GUEST)] {
            sim.stop(&lost).await;
            tokio::time::sleep(ELECTED).await;
            let line = Diagnostic {
                host: writer.clone(),
                component: Name::from_static("kernel"),
                line: lost.to_string(),
                lost: 0,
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
        topics: BTreeMap::from([(NOTES, Mode::Read)]),
        ..Grants::default()
    };
    let reader = Component {
        grants,
        ..sim.guest("probe", &[CLOUD])
    };
    let reader = Principal::Component(sim.place("reader", reader).await);
    let items = sim
        .log_as(&reader)
        .subscribe(&NOTES, None, Start::All)
        .await;
    let mut items = items.expect("admitted");
    assert_matches!(items.next().await, Some(Ok(Item::Bookmark(_))));
    sim.declare(|declaration| {
        let reader = declaration.components.get_mut("reader");
        reader.expect("placed").grants.topics.clear();
    })
    .await;
    assert_matches!(
        items.next().await,
        Some(Err(log::Error::PermissionDenied { author, topic, how: Mode::Read }))
            if author == reader && topic == NOTES
    );
    assert_matches!(items.next().await, None);
}

#[tokio::test(start_paused = true)]
async fn an_append_is_folded_once_the_table_reaches_its_offset() {
    let sim = logged().await;
    let log = sim.log_as(&Principal::Operator);
    let notes = Subscription::new(&log, &NOTES, None, Start::Newest).await;
    let mut notes = notes.expect("admitted");
    let mut table = Table::<u8>::default();
    let put = Put {
        topic: NOTES,
        key: "a".to_owned(),
        value: Some(vec![7]),
        when: None,
    };
    let appended = log
        .append(vec![put])
        .await
        .expect("appended")
        .expect("no conflict");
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
        log.append(vec![put])
            .await
            .expect("appended")
            .expect("no conflict");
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
    log.append(vec![old])
        .await
        .expect("appended")
        .expect("no conflict");
    tokio::time::sleep(Duration::from_secs(180)).await;
    let new = Put {
        topic: NOTES,
        key: "new".to_owned(),
        value: Some(vec![1]),
        when: None,
    };
    log.append(vec![new])
        .await
        .expect("appended")
        .expect("no conflict");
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
        let unanswered = tokio::time::timeout(ELECTED, status.get(&GUEST)).await;
        assert!(unanswered.is_err(), "no log answers within {ELECTED:?}");
        sim.run(Verb::Deploy {
            locket: None,
            yes: true,
        })
        .await;
        assert_matches!(status.get(&GUEST).await, Ok(Some(_)));
    }
}

#[tokio::test(start_paused = true)]
async fn the_log_hosts_are_the_declarations_log_hosts() {
    for seed in seeds() {
        let sim = Sim::builder(LOGS).seed(seed).start().await;
        let line = Diagnostic {
            host: CLOUD,
            component: Name::from_static("kernel"),
            line: String::new(),
            lost: 0,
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
async fn the_logs_protocol_is_admitted_from_members_alone() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).start().await;
        let member = sim.kernel(&GUEST).log().topic::<Status>();
        assert_matches!(member.get(&GUEST).await, Ok(_));
        let stranger = sim.stranger().await;
        let stranger = stranger.log().topic::<Status>();
        let unanswered = tokio::time::timeout(ELECTED, stranger.get(&GUEST)).await;
        assert!(
            unanswered.is_err(),
            "no log answers a stranger within {ELECTED:?}"
        );
    }
}

/// Places a probe on `cloud`, the leader, and `guest`, granted to write `topics`, and returns it
/// on each.
async fn writer(sim: &Sim, topics: &[TopicName]) -> [Principal; 2] {
    let grants = Grants {
        topics: topics
            .iter()
            .map(|topic| (topic.clone(), Mode::Write))
            .collect(),
        ..Grants::default()
    };
    let probe = Component {
        grants,
        ..sim.guest("probe", &[CLOUD, GUEST])
    };
    let placed = sim.place("writer", probe).await;
    let on = |host: Name| {
        Principal::Component(Placement {
            component: placed.component.clone(),
            host,
        })
    };
    [on(CLOUD), on(GUEST)]
}

/// Asserts that the log appends `put` as `author`'s.
async fn written(sim: &Sim, author: &Principal, put: Put) {
    let appended = sim.log_as(author).append(vec![put.clone()]).await;
    assert_matches!(appended, Ok(Ok(_)), "{author} writes `{}`", put.key);
}

/// Asserts that the log refuses `put` as `author`'s for its key.
async fn denied(sim: &Sim, author: &Principal, put: Put) {
    match sim.log_as(author).append(vec![put.clone()]).await {
        Err(log::Error::KeyDenied {
            author: denied,
            topic,
            key,
        }) => {
            assert_eq!((&denied, topic, key), (author, put.topic, put.key));
        }
        appended => panic!("{author} wrote `{}`: {appended:?}", put.key),
    }
}

#[tokio::test(start_paused = true)]
async fn a_hosts_component_cannot_write_another_hosts_status() {
    let sim = logged().await;
    let [_, guest] = writer(&sim, &[Status::TOPIC]).await;
    let declaration = sim.declaration();
    let status = |host: &Name| Put::set(&schema::test::status(&declaration, host));
    denied(&sim, &guest, status(&CLOUD)).await;
    written(&sim, &guest, status(&GUEST)).await;
}

#[tokio::test(start_paused = true)]
async fn a_hosts_component_cannot_write_another_hosts_switch() {
    let sim = logged().await;
    let [_, guest] = writer(&sim, &[Switch::TOPIC]).await;
    let serial = sim.declaration().serial;
    let switch = |host: Name| {
        Put::set(&Switch {
            host,
            serial,
            system: None,
            stage: Stage::Done(Err(SwitchError::Unconfirmed)),
        })
    };
    denied(&sim, &guest, switch(CLOUD)).await;
    written(&sim, &guest, switch(GUEST)).await;
}

#[tokio::test(start_paused = true)]
async fn a_host_that_is_no_builder_cannot_record_a_build() {
    let sim = logged().await;
    let [cloud, guest] = writer(&sim, &[Build::TOPIC]).await;
    let declaration = sim.declaration();
    let system = declaration.hosts[&CLOUD].system.as_ref().expect("a system");
    let build = Put::set(&Build {
        derivation: system.derivation.path.clone(),
        serial: declaration.serial,
        stage: BuildStage::Done(Err(BuildError::Rejected(String::from("forged")))),
    });
    denied(&sim, &cloud, build.clone()).await;
    written(&sim, &guest, build).await;
}

#[tokio::test(start_paused = true)]
async fn a_host_that_is_no_edge_cannot_publish_a_certificate_or_its_challenge() {
    let sim = logged().await;
    let [cloud, guest] = writer(&sim, &[Certificate::TOPIC, Order::TOPIC]).await;
    let certificate = |host: Name| {
        Put::set(&Certificate {
            host,
            name: HOSTNAME,
            chain: String::from("-----BEGIN CERTIFICATE-----"),
        })
    };
    let challenge = Put::set(&Order {
        name: HOSTNAME,
        attempt: 1,
        stage: OrderStage::Challenged { digest: [1; 32] },
    });
    denied(&sim, &guest, certificate(GUEST)).await;
    denied(&sim, &guest, certificate(CLOUD)).await;
    denied(&sim, &guest, challenge.clone()).await;
    written(&sim, &cloud, certificate(CLOUD)).await;
    written(&sim, &cloud, challenge).await;
}
