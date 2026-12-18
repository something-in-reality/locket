//! The database: a total order of events, each stored by a majority of the voters, with bodies
//! named by their hash. Each event is stamped with its author and the database's time, is read
//! through a single subscription, and is kept according to its topic's retention; a body is read
//! through an event that names it, verified against its hash.

use std::assert_matches;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use database::Contents;
use futures::StreamExt as _;
use manifest::{Locket, Role};
use parking_lot::Mutex;
use schema::certificate::Certificate;
use schema::database::{
    Body, Conflict, Database as _, Hash, Item, Offset, Put, Record, Start, Subscription, Table,
    VALUE,
};
use schema::declaration::{Mode, Platform, Signed};
use schema::kernel::{Diagnostic, Status};
use schema::native;
use schema::nix::{Build, BuildError, BuildStage, Stage, Switch, SwitchError};
use schema::test::{CLOUD, GUEST, HOSTNAME};
use schema::{Event as _, Hostname, Name, Placement, TopicName};
use tests::guests::probe::bindings::test::probe::probe as guest;
use tests::guests::probe::{Append, Read};
use tests::{EPOCH, Exit, Sim, Verb, app, each_seed, host, locket};
use tokio_util::task::AbortOnDropHandle;

/// Returns a locket of three voters: `guest`, which builds, `cloud` and `store`.
fn voters() -> Locket {
    Locket {
        hosts: BTreeMap::from([
            (
                GUEST,
                host(Platform::Aarch64Linux, [Role::Builder, Role::Database]),
            ),
            (CLOUD, host(Platform::Aarch64Linux, [Role::Database])),
            (STORE, host(Platform::Aarch64Linux, [Role::Database])),
        ]),
        apps: BTreeMap::new(),
        ..locket()
    }
}

/// The third voter of [`voters`].
const STORE: Name = Name::from_static("store");

/// The kernel, a native component of every host.
const KERNEL: Name = Name::from_static(native::KERNEL);

/// A topic used by the tests. The operator is granted every topic, and an app that is granted
/// this topic declares it.
const NOTES: TopicName = TopicName::from_static("test:notes@1");

/// The `topics` table of a `component.toml` that declares [`NOTES`] with forever retention. A
/// grant must name a topic that some component declares.
const STATED: &str = "\n[topics.\"test:notes@1\"]\nretention = \"forever\"\n";

/// A second topic like [`NOTES`].
const OTHER: TopicName = TopicName::from_static("test:other@1");

/// The `component.toml` of an app that configures only its memory.
const PLAIN: &str = "memory = \"64 MiB\"\n";

/// The time the voters take to converge on a declaration's membership and elect a leader. It is
/// well above openraft's election timeout.
const ELECTED: Duration = Duration::from_secs(30);

/// The time within which the leader applies each topic's retention: a minute, and a little.
const RETAINED: Duration = Duration::from_secs(70);

/// The number of appends made while a fold is resumed, one every [`BETWEEN`].
const APPENDS: u64 = 8;

/// The time between two appends while a fold is resumed. It is half the period of the topic that
/// keeps one event, so some events expire before the fold resumes.
const BETWEEN: Duration = Duration::from_secs(30);

/// Returns the kernel of `host`.
fn kernel(host: Name) -> Placement {
    Placement {
        component: KERNEL,
        host,
    }
}

/// Returns the component `component` on `host`.
fn placed(component: &str, host: Name) -> Placement {
    Placement {
        component: component.parse().expect("a component's name"),
        host,
    }
}

/// Returns the canonical locket with each of `apps`, given as its name and its hosts.
fn with_apps(apps: &[(&str, &[Name])]) -> Locket {
    let mut locket = locket();
    for (name, hosts) in apps {
        let name = name.parse().expect("an app's name");
        locket.apps.insert(name, app(hosts.iter().cloned(), []));
    }
    locket
}

/// Returns a `component.toml` granted `topics`, each with its mode, and declaring `produced`,
/// the TOML of its `topics` table, if not empty.
fn granted(topics: &[(&TopicName, Mode)], produced: &str) -> String {
    let topics: Vec<String> = topics
        .iter()
        .map(|(topic, mode)| {
            let mode = match mode {
                Mode::Read => "read",
                Mode::Write => "write",
            };
            format!("\"{topic}\" = \"{mode}\"")
        })
        .collect();
    let topics = topics.join(", ");
    format!("memory = \"64 MiB\"\n\n[grants]\ntopics = {{ {topics} }}\n{produced}")
}

/// Returns a diagnostic line from the kernel.
fn line(text: &str) -> Diagnostic {
    Diagnostic {
        component: KERNEL,
        line: text.to_owned(),
        lost: 0,
    }
}

/// Returns a put of `value` as the newest value of `key` on [`NOTES`].
fn note(key: &str, value: Option<Vec<u8>>) -> Put<Contents> {
    Put {
        topic: NOTES,
        key: key.to_owned(),
        value,
        body: None,
        expected: None,
    }
}

/// Returns the contents `bytes`, as a client of the database writes them.
fn contents(bytes: &[u8]) -> Contents {
    futures::stream::iter([Ok(Bytes::copy_from_slice(bytes))]).boxed()
}

/// Returns each key of [`NOTES`] with its value, in the database's order.
async fn notes(sim: &Sim) -> Vec<(String, Option<Vec<u8>>)> {
    let records = sim.records(&NOTES).await.into_iter();
    records.map(|record| (record.key, record.value)).collect()
}

#[test]
fn every_acknowledged_append_is_held_once_in_order() {
    each_seed(async || {
        let sim = Sim::new(voters()).await;
        let ledger = sim.ledger();
        let faults = sim.faults(&[GUEST, CLOUD, STORE]);
        tokio::time::sleep(Duration::from_secs(60)).await;
        faults.end().await;
        sim.held(ledger).await;
    });
}

#[test]
fn a_voter_lost_loses_nothing() {
    each_seed(async || {
        let sim = Sim::new(voters()).await;
        let ledger = sim.ledger();
        tokio::time::sleep(Duration::from_secs(10)).await;
        sim.host(&STORE).lose().await;
        sim.deploy().await;
        tokio::time::sleep(Duration::from_secs(30)).await;
        sim.host(&GUEST).stop().await;
        sim.held(ledger).await;
    });
}

#[test]
fn a_subscription_resumes_after_its_member_is_lost_without_repeating() {
    each_seed(async || {
        let sim = Sim::new(voters()).await;
        let ledger = sim.ledger();
        let log = sim.operator().database();
        let mut items = (log.subscribe(&Diagnostic::TOPIC, None, Start::All))
            .await
            .expect("the operator reads every topic");
        let read: Arc<Mutex<Vec<Record>>> = Arc::default();
        let reading = Arc::clone(&read);
        let _reader = AbortOnDropHandle::new(tokio::spawn(async move {
            while let Some(item) = items.next().await {
                match item.expect("the subscription resumes on its own") {
                    Item::Event(record) => reading.lock().push(record),
                    Item::Bookmark(_) => {}
                }
            }
        }));
        for voter in [CLOUD, GUEST, STORE] {
            tokio::time::sleep(Duration::from_secs(5)).await;
            sim.host(&voter).stop().await;
            tokio::time::sleep(Duration::from_secs(15)).await;
            sim.host(&voter).start().await;
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
        let acknowledged = ledger.acknowledged();
        drop(ledger);
        assert!(
            !acknowledged.is_empty(),
            "the database acknowledged appends"
        );
        let counts = |read: &[Record]| -> Vec<u64> {
            let lines = (read.iter().cloned())
                .filter_map(|record| record.decode::<Diagnostic>().ok()?.value);
            let counts = lines.filter_map(|line| line.line.parse().ok());
            counts
                .filter(|count| acknowledged.contains(count))
                .collect()
        };
        sim.until(async || (counts(&read.lock()).len() == acknowledged.len()).then_some(()))
            .await;
        let read = read.lock().clone();
        let offsets: Vec<Offset> = read.iter().map(|record| record.offset).collect();
        assert!(
            offsets.windows(2).all(|two| two[0] < two[1]),
            "no item is repeated"
        );
        assert_eq!(counts(&read), acknowledged);
    });
}

#[test]
fn every_host_reads_one_order() {
    each_seed(async || {
        let sim = Sim::new(voters()).await;
        let ledger = sim.ledger();
        let faults = sim.faults(&[GUEST, CLOUD, STORE]);
        tokio::time::sleep(Duration::from_secs(30)).await;
        faults.end().await;
        drop(ledger);
        tokio::time::sleep(Duration::from_secs(10)).await;
        let mut orders = Vec::new();
        for host in [GUEST, CLOUD, STORE] {
            let log = sim.component(&kernel(host)).database();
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
    });
}

#[test]
fn a_read_sees_every_acknowledged_append() {
    each_seed(async || {
        let sim = Sim::new(voters()).await;
        for (a, b) in [(GUEST, CLOUD), (CLOUD, STORE), (STORE, GUEST)] {
            let line = line(b.as_str());
            let lines = sim.component(&kernel(a)).topic::<Diagnostic>();
            let offset = lines.publish(&line).await.expect("acknowledged");
            let newest = sim.component(&kernel(b)).topic::<Diagnostic>();
            let newest = newest.newest().await.expect("the database answers");
            let newest = newest.map(|record| (record.offset, record.value));
            assert_eq!(newest, Some((offset, Some(line))));
        }
    });
}

#[test]
fn a_conflict_names_the_keys_newest_offset() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let log = sim.operator().database();
        let put = || note("a", Some(vec![1]));
        let append = async |put| log.append(vec![put]).await.expect("appended");
        let read = append(put()).await.expect("no conflict");
        let newer = append(put()).await.expect("no conflict");
        let stale = append(put().expected(read)).await;
        let conflict = Conflict {
            index: 0,
            newest: newer,
        };
        assert_eq!(stale, Err(conflict));
        let created = append(note("b", Some(vec![1])).expected(Offset::ZERO)).await;
        assert_matches!(created, Ok(_), "a key with no value is expected at zero");
    });
}

#[test]
fn a_batch_is_appended_whole_or_not_at_all() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let log = sim.operator().database();
        let b = || note("b", Some(vec![1]));
        let appended = log.append(vec![b()]).await.expect("appended");
        appended.expect("no conflict");
        let before = sim.records(&NOTES).await;
        let batch = log
            .append(vec![note("a", Some(vec![1])), b().expected(Offset::ZERO)])
            .await;
        assert_matches!(batch, Ok(Err(Conflict { index: 1, .. })));
        assert_eq!(sim.records(&NOTES).await, before);
    });
}

#[test]
fn a_topic_is_read_and_written_only_as_granted() {
    each_seed(async || {
        let cloud: &[Name] = &[CLOUD];
        let apps = [("reader", cloud), ("writer", cloud), ("neither", cloud)];
        let sim = Sim::builder(with_apps(&apps))
            .app(
                "github:test/reader",
                "probe",
                &granted(&[(&NOTES, Mode::Read)], ""),
            )
            .app(
                "github:test/writer",
                "probe",
                &granted(&[(&NOTES, Mode::Write)], STATED),
            )
            .app("github:test/neither", "probe", PLAIN)
            .start()
            .await;
        for (name, reads, writes) in [
            ("reader", true, false),
            ("writer", true, true),
            ("neither", false, false),
        ] {
            let probe = placed(name, CLOUD);
            let append = Append {
                topic: NOTES.to_string(),
                key: name.to_owned(),
                value: vec![1],
                body: None,
            };
            let appended = sim.operator().call(&probe, append).await;
            assert_eq!(
                matches!(appended, Ok(Ok(_))),
                writes,
                "{name}: {appended:?}"
            );
            let author = schema::Principal::Component(probe.clone());
            let log = sim.component(&probe).database();
            match log.append(vec![note("a", Some(vec![1]))]).await {
                Ok(_) => assert!(writes, "{name} wrote"),
                Err(database::Error::Denied {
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
                Err(database::Error::Denied {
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
    });
}

#[test]
fn a_keys_newest_event_is_its_value_and_a_removal_unbinds_it() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let log = sim.operator().database();
        let (one, two) = (note("a", Some(vec![1])), note("a", Some(vec![2])));
        let appended = log.append(vec![one, two]).await.expect("appended");
        appended.expect("no conflict");
        let newest = async || {
            let items = Subscription::new(&log, &NOTES, Some("a"), Start::Newest).await;
            let mut items = items.expect("admitted");
            let mut table = Table::<u8>::default();
            items.changed(&mut table).await.expect("admitted");
            table.get("a").map(|record| record.value)
        };
        assert_eq!(newest().await, Some(Some(2)));
        let removed = log.append(vec![note("a", None)]).await.expect("appended");
        removed.expect("no conflict");
        assert_eq!(newest().await, None);
        let values: Vec<_> = notes(&sim)
            .await
            .into_iter()
            .map(|(_, value)| value)
            .collect();
        assert_eq!(values, [Some(vec![1]), Some(vec![2]), None]);
    });
}

#[test]
fn an_event_with_no_key_is_the_empty_keys() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let line = line("a line");
        let diagnostics = sim.operator().topic::<Diagnostic>();
        let offset = diagnostics.publish(&line).await.expect("appended");
        let newest = diagnostics.newest().await.expect("the database answers");
        let newest = newest.map(|record| (record.offset, record.key, record.value));
        assert_eq!(newest, Some((offset, String::new(), Some(line))));
    });
}

#[test]
fn offsets_are_one_sequence_across_topics() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let other = Put {
            topic: OTHER,
            ..note("a", Some(vec![1]))
        };
        let log = sim.operator().database();
        let puts = vec![note("a", Some(vec![1])), other, note("a", Some(vec![1]))];
        let first = log.append(puts).await;
        let first = first.expect("appended").expect("no conflict");
        let offsets = async |topic: &TopicName| {
            let records = sim.records(topic).await.into_iter();
            records.map(|record| record.offset).collect::<Vec<_>>()
        };
        assert_eq!(offsets(&NOTES).await, [first, first.next().next()]);
        assert_eq!(offsets(&OTHER).await, [first.next()]);
    });
}

#[test]
fn each_event_is_stamped_with_its_author_and_the_databases_time() {
    each_seed(async || {
        let writes = granted(&[(&NOTES, Mode::Write)], STATED);
        let sim = Sim::builder(with_apps(&[("writer", &[CLOUD])]))
            .app("github:test/writer", "web", &writes)
            .start()
            .await;
        let writer = placed("writer", CLOUD);
        let log = sim.component(&writer).database();
        let appended = log.append(vec![note("a", Some(vec![1]))]).await;
        appended.expect("appended").expect("no conflict");
        tokio::time::sleep(Duration::from_secs(60)).await;
        let appended = log
            .append(vec![note("a", Some(vec![1]))])
            .await
            .expect("appended");
        appended.expect("no conflict");
        let records = sim.records(&NOTES).await;
        let authors: Vec<_> = records.iter().map(|record| record.author.clone()).collect();
        let author = schema::Principal::Component(writer);
        assert_eq!(authors, [author.clone(), author]);
        let (first, second) = (records[0].time, records[1].time);
        assert!(u128::from(first) >= EPOCH.as_millis(), "{first}");
        assert!(
            (60_000..61_000).contains(&(second - first)),
            "{first} then {second}"
        );
    });
}

#[test]
fn a_subscription_yields_the_topic_as_it_stood_then_a_bookmark_then_each_batch() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let log = sim.operator().database();
        let put = || note("a", Some(vec![1]));
        let held = log.append(vec![put(), put()]).await;
        let held = held.expect("appended").expect("no conflict");
        let items = log.subscribe(&NOTES, None, Start::All).await;
        let mut items = items.expect("admitted");
        let mut offset = async || match items.next().await.expect("an item").expect("admitted") {
            Item::Event(record) => Ok(record.offset),
            Item::Bookmark(offset) => Err(offset >= held.next()),
        };
        let stood = [offset().await, offset().await, offset().await];
        assert_eq!(stood, [Ok(held), Ok(held.next()), Err(true)]);
        let appended = log.append(vec![put()]).await;
        let appended = appended.expect("appended").expect("no conflict");
        assert_eq!([offset().await, offset().await], [Ok(appended), Err(true)]);
    });
}

#[test]
fn a_newest_subscription_never_yields_an_event_its_batch_replaces() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let log = sim.operator().database();
        let put = |key: &str, value| note(key, Some(vec![value]));
        let held = vec![put("a", 1), put("b", 1), put("a", 2)];
        log.append(held)
            .await
            .expect("appended")
            .expect("no conflict");
        let items = log.subscribe(&NOTES, None, Start::Newest).await;
        let mut items = items.expect("admitted");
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
    });
}

#[test]
fn a_fold_resumed_after_any_offset_equals_the_fold_from_the_start() {
    each_seed(async || {
        for keep in [
            "retention = \"forever\"",
            "retention = \"60s\"",
            "compact = true",
        ] {
            let reads = granted(
                &[(&NOTES, Mode::Read)],
                &format!("\n[topics.\"{NOTES}\"]\n{keep}\n"),
            );
            let sim = Sim::builder(with_apps(&[("reader", &[GUEST])]))
                .app("github:test/reader", "probe", &reads)
                .start()
                .await;
            let log = sim.operator().database();
            let reading = sim.component(&placed("reader", GUEST)).database();
            let resumed = Subscription::new(&reading, &NOTES, None, Start::Newest).await;
            let mut resumed = resumed.expect("admitted");
            let (mut folded, mut newest) = (Table::<u8>::default(), None);
            for append in 0..=APPENDS {
                if append == sim.seed() % APPENDS {
                    if let Some(newest) = newest {
                        resumed.reach(&mut folded, newest).await.expect("admitted");
                    }
                    sim.partition(&GUEST, &CLOUD);
                }
                let key = ["a", "b", "c"][usize::try_from(append % 3).expect("small")];
                let value = (append % 4 != 3).then(|| vec![u8::try_from(append).expect("small")]);
                let appended = log.append(vec![note(key, value)]).await;
                newest = Some(appended.expect("appended").expect("no conflict"));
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
            assert_eq!(rows(&folded), rows(&whole), "{keep}");
        }
    });
}

#[test]
fn a_subscription_outlasts_the_loss_of_a_database_host_without_a_repeat() {
    each_seed(async || {
        let sim = Sim::new(voters()).await;
        let log = sim.operator().database();
        let items = log.subscribe(&Diagnostic::TOPIC, None, Start::All).await;
        let mut items = items.expect("admitted");
        let mut read = Vec::new();
        for (lost, writer) in [(GUEST, CLOUD), (CLOUD, STORE), (STORE, GUEST)] {
            let lost = sim.host(&lost);
            lost.stop().await;
            tokio::time::sleep(ELECTED).await;
            let lines = sim.component(&kernel(writer)).topic::<Diagnostic>();
            let appended = lines.publish(&line("a line")).await.expect("acknowledged");
            while read.last() != Some(&appended) {
                let item = items.next().await.expect("an item").expect("admitted");
                if let Item::Event(record) = item {
                    read.push(record.offset);
                }
            }
            lost.start().await;
            tokio::time::sleep(ELECTED).await;
        }
        let held = sim.records(&Diagnostic::TOPIC).await.into_iter();
        assert_eq!(read, held.map(|record| record.offset).collect::<Vec<_>>());
    });
}

#[test]
fn a_subscription_ends_rejected_once_its_grant_is_withdrawn() {
    each_seed(async || {
        let reads = granted(&[(&NOTES, Mode::Read)], STATED);
        let sim = Sim::builder(with_apps(&[("reader", &[CLOUD])]))
            .app("github:test/reader", "probe", &reads)
            .app("github:test/unread", "probe", PLAIN)
            .start()
            .await;
        let reader = placed("reader", CLOUD);
        let items = sim.component(&reader).database();
        let items = items.subscribe(&NOTES, None, Start::All).await;
        let mut items = items.expect("admitted");
        assert_matches!(items.next().await, Some(Ok(Item::Bookmark(_))));
        sim.lock("reader", "github:test/unread");
        sim.deploy().await;
        let author = schema::Principal::Component(reader);
        assert_matches!(
            items.next().await,
            Some(Err(database::Error::Denied { author: denied, topic, how: Mode::Read }))
                if denied == author && topic == NOTES
        );
        assert_matches!(items.next().await, None);
    });
}

#[test]
fn an_append_is_folded_once_the_table_reaches_its_offset() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let log = sim.operator().database();
        let notes = Subscription::new(&log, &NOTES, None, Start::Newest).await;
        let mut notes = notes.expect("admitted");
        let mut table = Table::<u8>::default();
        let appended = log.append(vec![note("a", Some(vec![7]))]).await;
        let appended = appended.expect("appended").expect("no conflict");
        notes.reach(&mut table, appended).await.expect("admitted");
        let folded = table.get("a").map(|record| (record.offset, record.value));
        assert_eq!(folded, Some((appended, Some(7))));
    });
}

#[test]
fn a_value_past_its_limit_is_rejected() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let log = sim.operator().database();
        let put = |bytes| note("a", Some(vec![0; bytes]));
        assert_matches!(log.append(vec![put(VALUE)]).await, Ok(Ok(_)));
        assert_matches!(
            log.append(vec![put(VALUE + 1)]).await,
            Err(database::Error::Invalid(_))
        );
    });
}

/// Starts the canonical locket with an app on `cloud` that configures how [`NOTES`] keeps its
/// events with `keep`, either its `retention` or `compact = true`.
async fn keeping(keep: &str) -> Sim {
    let produces = format!("{PLAIN}\n[topics.\"{NOTES}\"]\n{keep}\n");
    Sim::builder(with_apps(&[("notes", &[CLOUD])]))
        .app("github:test/notes", "probe", &produces)
        .start()
        .await
}

#[test]
fn a_compacted_topic_keeps_the_newest_of_each_key() {
    each_seed(async || {
        let sim = keeping("compact = true").await;
        let log = sim.operator().database();
        for (key, value) in [("a", 1), ("b", 1), ("a", 2), ("b", 2)] {
            let appended = log.append(vec![note(key, Some(vec![value]))]).await;
            appended.expect("appended").expect("no conflict");
        }
        tokio::time::sleep(RETAINED).await;
        let kept = [
            ("a".to_owned(), Some(vec![2])),
            ("b".to_owned(), Some(vec![2])),
        ];
        assert_eq!(notes(&sim).await, kept);
    });
}

#[test]
fn a_period_topic_drops_events_older_than_its_period_and_removes_their_keys() {
    each_seed(async || {
        let sim = keeping("retention = \"300s\"").await;
        let log = sim.operator().database();
        let old = log.append(vec![note("old", Some(vec![1]))]).await;
        old.expect("appended").expect("no conflict");
        tokio::time::sleep(Duration::from_secs(200)).await;
        let new = log.append(vec![note("new", Some(vec![1]))]).await;
        new.expect("appended").expect("no conflict");
        tokio::time::sleep(Duration::from_secs(220)).await;
        let kept = [("new".to_owned(), Some(vec![1])), ("old".to_owned(), None)];
        assert_eq!(notes(&sim).await, kept);
    });
}

#[test]
fn a_forever_topic_keeps_every_event() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        for _ in 0..3 {
            sim.nix().change(&GUEST);
            sim.deploy().await;
        }
        let locket = schema::test::root(sim.seed()).child(&schema::test::LOCKET);
        let records = sim.records(&Signed::TOPIC).await.into_iter();
        let serials: Vec<u64> = records
            .map(|record| {
                let signed = record.decode::<Signed>().expect("a declaration").value;
                let signed = signed.expect("a declaration is published");
                signed
                    .open(&locket.id())
                    .expect("the locket signed it")
                    .serial
            })
            .collect();
        assert_eq!(serials, [1, 2, 3, 4]);
    });
}

#[test]
fn only_the_first_declaration_begins_the_database() {
    each_seed(async || {
        let sim = Sim::builder(voters()).undeclared().start().await;
        let status = sim.component(&kernel(GUEST)).topic::<Status>();
        let unanswered = tokio::time::timeout(ELECTED, status.get(&GUEST)).await;
        assert!(
            unanswered.is_err(),
            "no database answers within {ELECTED:?}"
        );
        sim.deploy().await;
        assert_matches!(status.get(&GUEST).await, Ok(Some(_)));
    });
}

#[test]
fn the_voters_are_the_declarations_databases() {
    each_seed(async || {
        let sim = Sim::new(voters()).await;
        sim.configure(|locket| {
            let store = locket.hosts.get_mut(&STORE).expect("the store");
            store.roles.remove(&Role::Database);
        });
        sim.deploy().await;
        tokio::time::sleep(ELECTED).await;
        sim.host(&GUEST).stop().await;
        tokio::time::sleep(ELECTED).await;
        let cloud = sim.component(&kernel(CLOUD)).topic::<Diagnostic>();
        let line = line("");
        assert_matches!(
            cloud.publish(&line).await,
            Err(database::Error::Unavailable(_))
        );
        sim.host(&GUEST).start().await;
        sim.configure(|locket| *locket = voters());
        sim.deploy().await;
        tokio::time::sleep(ELECTED).await;
        sim.host(&GUEST).stop().await;
        tokio::time::sleep(ELECTED).await;
        assert_matches!(cloud.publish(&line).await, Ok(_));
    });
}

#[test]
fn a_stranger_reaches_no_member() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let member = sim.component(&kernel(GUEST)).topic::<Status>();
        let stranger = sim.stranger().await;
        let stranger = stranger.topic::<Status>();
        let guest = GUEST;
        let (member, stranger) = tokio::join!(
            tokio::time::timeout(ELECTED, member.get(&guest)),
            tokio::time::timeout(ELECTED, stranger.get(&guest)),
        );
        assert_matches!(member, Ok(Ok(Some(_))), "a member is answered");
        assert!(
            stranger.is_err(),
            "no member answers a stranger within {ELECTED:?}"
        );
    });
}

/// Starts the canonical locket with a probe granted to write `topics` on `cloud`, the leader, and
/// on `guest`, and returns the probe's placement on each.
async fn writer(topics: &[TopicName]) -> (Sim, [Placement; 2]) {
    let topics: Vec<(&TopicName, Mode)> = topics.iter().map(|topic| (topic, Mode::Write)).collect();
    let sim = Sim::builder(with_apps(&[("writer", &[CLOUD, GUEST])]))
        .app("github:test/writer", "probe", &granted(&topics, ""))
        .start()
        .await;
    (sim, [placed("writer", CLOUD), placed("writer", GUEST)])
}

/// Returns `put`, which has no body, as a client appends it.
fn sent(put: &Put<()>) -> Put<Contents> {
    put.clone().map_body(|()| contents(b""))
}

/// Asserts that the database appends `put` with `author` as its author.
async fn written(sim: &Sim, author: &Placement, put: Put<()>) {
    let appended = sim
        .component(author)
        .database()
        .append(vec![sent(&put)])
        .await;
    assert_matches!(appended, Ok(Ok(_)), "{author:?} writes `{}`", put.key);
}

/// Asserts that the database refuses `put` from `author`, whose grant lets it write the topic,
/// because the topic's event type does not let its host write the key.
async fn denied(sim: &Sim, author: &Placement, put: Put<()>) {
    let principal = schema::Principal::Component(author.clone());
    match sim
        .component(author)
        .database()
        .append(vec![sent(&put)])
        .await
    {
        Err(database::Error::Denied {
            author: denied,
            topic,
            how: Mode::Write,
        }) => {
            assert_eq!((&denied, topic), (&principal, put.topic));
        }
        appended => panic!("{principal} wrote `{}`: {appended:?}", put.key),
    }
}

#[test]
fn a_hosts_component_cannot_write_another_hosts_status() {
    each_seed(async || {
        let (sim, [_, guest]) = writer(&[Status::TOPIC]).await;
        let declaration = sim.declaration();
        let status = |host: &Name| Put::set(&schema::test::status(&declaration, host));
        denied(&sim, &guest, status(&CLOUD)).await;
        written(&sim, &guest, status(&GUEST)).await;
    });
}

#[test]
fn a_hosts_component_cannot_write_another_hosts_switch() {
    each_seed(async || {
        let (sim, [_, guest]) = writer(&[Switch::TOPIC]).await;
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
    });
}

#[test]
fn a_host_that_is_no_builder_cannot_record_a_build() {
    each_seed(async || {
        let (sim, [cloud, guest]) = writer(&[Build::TOPIC]).await;
        let declaration = sim.declaration();
        let system = declaration.hosts[&CLOUD].system.as_ref().expect("a system");
        let build = Put::set(&Build {
            derivation: system.derivation.path.clone(),
            serial: declaration.serial,
            stage: BuildStage::Done(Err(BuildError::Rejected(String::from("forged")))),
        });
        denied(&sim, &cloud, build.clone()).await;
        written(&sim, &guest, build).await;
    });
}

#[test]
fn a_host_that_is_not_the_orderer_cannot_publish_a_certificate() {
    each_seed(async || {
        let (sim, [cloud, guest]) = writer(&[Certificate::TOPIC]).await;
        let certificate = Put::set(&Certificate {
            name: HOSTNAME,
            chain: String::from("-----BEGIN CERTIFICATE-----"),
        });
        denied(&sim, &guest, certificate.clone()).await;
        written(&sim, &cloud, certificate).await;
    });
}

/// Returns a locket of `cloud`, the voter, and `guest`, which builds and keeps a replica.
fn replicated() -> Locket {
    Locket {
        hosts: BTreeMap::from([
            (
                GUEST,
                host(Platform::Aarch64Linux, [Role::Builder, Role::Replica]),
            ),
            (CLOUD, host(Platform::Aarch64Linux, [Role::Database])),
        ]),
        apps: BTreeMap::new(),
        ..locket()
    }
}

/// A body.
const OLD: &[u8] = b"content";

/// Another body, of the same length as [`OLD`].
const NEW: &[u8] = b"changed";

/// Starts `locket` with the app `probe` on `host`, granted [`NOTES`] as `mode`, which it declares,
/// and the app `stranger` beside it, granted nothing. Returns the simulation and the probe.
async fn probed(mut locket: Locket, host: Name, mode: Mode) -> (Sim, Placement) {
    for name in ["probe", "stranger"] {
        let name = Name::from_static(name);
        locket.apps.insert(name, app([host.clone()], []));
    }
    let sim = Sim::builder(locket)
        .app(
            "github:test/probe",
            "probe",
            &granted(&[(&NOTES, mode)], STATED),
        )
        .app("github:test/stranger", "probe", PLAIN)
        .start()
        .await;
    (sim, placed("probe", host))
}

/// Returns the probe's request to append `body` as the body of the note `key`.
fn attach(key: &str, body: &[u8]) -> Append {
    Append {
        topic: NOTES.to_string(),
        key: key.to_owned(),
        value: vec![1],
        body: Some(guest::Body {
            bytes: body.to_vec(),
            finished: true,
        }),
    }
}

/// Returns the probe's request to read the body of `bytes`.
fn read(bytes: &[u8]) -> Read {
    Read {
        hash: Hash::of(bytes).0.to_vec(),
    }
}

/// Returns each body that `host` keeps, by its name in the store: `bodies/<hash>/<generation>`.
async fn kept(sim: &Sim, host: &Name) -> Vec<String> {
    use object_store::ObjectStore as _;
    let listed = sim.host(host).bodies().list(None);
    let listed: Vec<_> = listed.collect().await;
    let listed = listed
        .into_iter()
        .map(|meta| meta.expect("listed").location.to_string());
    listed.filter(|name| name.starts_with("bodies/")).collect()
}

/// Returns whether `host` keeps the body of `bytes`.
async fn keeps(sim: &Sim, host: &Name, bytes: &[u8]) -> bool {
    let prefix = format!("bodies/{}/", Hash::of(bytes));
    kept(sim, host)
        .await
        .iter()
        .any(|name| name.starts_with(&prefix))
}

#[test]
fn an_event_names_its_body_by_hash_and_size() {
    each_seed(async || {
        let (sim, probe) = probed(locket(), CLOUD, Mode::Write).await;
        let appended = sim.operator().call(&probe, attach("a", OLD)).await;
        assert_matches!(appended, Ok(Ok(_)));
        let body = Body {
            hash: Hash::of(OLD),
            size: u64::try_from(OLD.len()).expect("small"),
        };
        let records = sim.records(&NOTES).await.into_iter();
        let records: Vec<_> = records
            .map(|record| (record.key, record.author, record.body))
            .collect();
        let author = schema::Principal::Component(probe.clone());
        assert_eq!(records, [("a".to_owned(), author, Some(body))]);
        assert_eq!(
            sim.operator().call(&probe, read(OLD)).await,
            Ok(Ok(OLD.to_vec()))
        );
    });
}

#[test]
fn a_body_is_verified_against_its_hash_as_it_is_read() {
    each_seed(async || {
        use object_store::ObjectStoreExt as _;
        let (sim, probe) = probed(locket(), CLOUD, Mode::Write).await;
        let appended = sim.operator().call(&probe, attach("a", OLD)).await;
        assert_matches!(appended, Ok(Ok(_)));
        let [name] = &kept(&sim, &CLOUD).await[..] else {
            panic!("cloud keeps one body");
        };
        let path = object_store::path::Path::from(name.as_str());
        let corrupted = sim
            .host(&CLOUD)
            .bodies()
            .put(&path, NEW.to_vec().into())
            .await;
        corrupted.expect("the disk is written");
        assert_matches!(sim.operator().call(&probe, read(OLD)).await, Ok(Err(_)));
    });
}

#[test]
fn an_unfinished_body_appends_nothing() {
    each_seed(async || {
        let (sim, probe) = probed(locket(), CLOUD, Mode::Write).await;
        let unfinished = Append {
            body: Some(guest::Body {
                bytes: OLD.to_vec(),
                finished: false,
            }),
            ..attach("a", OLD)
        };
        assert_matches!(sim.operator().call(&probe, unfinished).await, Ok(Err(_)));
        assert_eq!(sim.records(&NOTES).await, Vec::new());
    });
}

#[test]
fn a_body_is_read_only_through_an_event_its_reader_may_read() {
    each_seed(async || {
        let (sim, probe) = probed(locket(), CLOUD, Mode::Write).await;
        let appended = sim.operator().call(&probe, attach("a", OLD)).await;
        assert_matches!(appended, Ok(Ok(_)));
        let stranger = placed("stranger", CLOUD);
        assert_matches!(sim.operator().call(&stranger, read(OLD)).await, Ok(Err(_)));
        let unnamed = sim.operator().call(&probe, read(NEW)).await;
        assert_matches!(unnamed, Ok(Err(_)));
        let operator = sim.operator().database();
        let read = operator
            .read(&Hash::of(OLD))
            .await
            .expect("the operator reads every topic");
        let bytes: Vec<Bytes> = read.map(|chunk| chunk.expect("whole")).collect().await;
        assert_eq!(bytes.concat(), OLD);
    });
}

#[test]
fn a_host_that_is_no_member_keeps_no_body() {
    each_seed(async || {
        let (sim, probe) = probed(locket(), GUEST, Mode::Write).await;
        let appended = sim.operator().call(&probe, attach("a", OLD)).await;
        assert_matches!(appended, Ok(Ok(_)));
        let held = (
            keeps(&sim, &CLOUD, OLD).await,
            keeps(&sim, &GUEST, OLD).await,
        );
        assert_eq!(held, (true, false));
        assert_eq!(
            sim.operator().call(&probe, read(OLD)).await,
            Ok(Ok(OLD.to_vec()))
        );
    });
}

#[test]
fn a_replica_fetches_each_body_it_lacks() {
    each_seed(async || {
        let (sim, probe) = probed(replicated(), CLOUD, Mode::Write).await;
        sim.partition(&CLOUD, &GUEST);
        for (key, body) in [("a", OLD), ("b", NEW)] {
            let appended = sim.operator().call(&probe, attach(key, body)).await;
            assert_matches!(appended, Ok(Ok(_)));
        }
        assert!(!keeps(&sim, &GUEST, OLD).await);
        sim.heal(&CLOUD, &GUEST);
        let fetched = async || {
            let both = keeps(&sim, &GUEST, OLD).await && keeps(&sim, &GUEST, NEW).await;
            both.then_some(())
        };
        sim.until(fetched).await;
    });
}

#[test]
fn an_acknowledged_body_is_kept_by_a_majority_of_the_voters() {
    each_seed(async || {
        let (sim, probe) = probed(voters(), CLOUD, Mode::Write).await;
        for body in [OLD, NEW] {
            let appended = sim.operator().call(&probe, attach("a", body)).await;
            assert_matches!(appended, Ok(Ok(_)));
            let mut keeping = 0;
            for host in [GUEST, CLOUD, STORE] {
                keeping += usize::from(keeps(&sim, &host, body).await);
            }
            assert!(keeping >= 2, "{keeping} of three voters keep the body");
        }
    });
}

#[test]
fn a_body_named_twice_is_kept_once() {
    each_seed(async || {
        let (sim, probe) = probed(locket(), CLOUD, Mode::Write).await;
        for key in ["a", "b"] {
            let appended = sim.operator().call(&probe, attach(key, OLD)).await;
            assert_matches!(appended, Ok(Ok(_)));
        }
        assert_eq!(kept(&sim, &CLOUD).await.len(), 1);
    });
}

#[test]
fn the_lockets_bucket_keeps_its_bodies() {
    each_seed(async || {
        let mut bucketed = locket();
        bucketed.relay = Some(Hostname::from_static("relay.example.org"));
        let bucket =
            serde_json::json!({ "google-cloud": { "account": "acme", "bucket": "bodies" } });
        bucketed.bucket = Some(serde_json::from_value(bucket).expect("a bucket"));
        bucketed
            .apps
            .insert(Name::from_static("probe"), app([CLOUD], []));
        let sim = Sim::builder(bucketed)
            .app(
                "github:test/probe",
                "probe",
                &granted(&[(&NOTES, Mode::Write)], STATED),
            )
            .undeclared()
            .start()
            .await;
        let deploy = Verb::Deploy {
            locket: None,
            yes: true,
        };
        let deployed = sim.run(deploy).await;
        assert_matches!(deployed.exit, Ok(Exit::Converged), "{}", deployed.text);
        let probe = placed("probe", CLOUD);
        let appended = sim.operator().call(&probe, attach("a", OLD)).await;
        assert_matches!(appended, Ok(Ok(_)));
        let prefix = format!("bodies/{}/", Hash::of(OLD));
        let held = {
            let google = sim.google();
            let mut objects = google.objects.iter();
            let held = objects.find(|((_, name), _)| name.starts_with(&prefix));
            held.map(|(_, bytes)| bytes.clone())
        };
        assert_eq!(held.as_deref(), Some(OLD));
        assert_eq!(kept(&sim, &CLOUD).await, Vec::<String>::new());
        assert_eq!(
            sim.operator().call(&probe, read(OLD)).await,
            Ok(Ok(OLD.to_vec()))
        );
    });
}
