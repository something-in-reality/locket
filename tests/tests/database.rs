//! The database: a total order of events, stored on one host, with bodies named by their hash. Each event is stamped with its author and the database's time, is
//! read through a single subscription, and is kept according to its topic's retention; a body is
//! read through an event that names it, verified against its hash.

use std::assert_matches;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use database::Contents;
use futures::StreamExt as _;
use manifest::Locket;
use parking_lot::Mutex;
use schema::certificate::Certificate;
use schema::database::{
    Body, Conflict, Database as _, Expected, Hash, Item, Offset, Put, Record, Start, Subscription,
    Table,
};
use schema::declaration::{Envelope, Platform};
use schema::interface::database::{READ, WRITE};
use schema::kernel::{Diagnostic, Ended, State, Status};
use schema::native::{self, KERNEL};
use schema::nix::{Build, BuildError, BuildStage, Stage, Switch, SwitchError};
use schema::test::{CLOUD, GUEST, HOSTNAME};
use schema::{
    Event as _, Hostname, Interface, Name, OPERATOR, Placement, Report, Retention, Site, TopicName,
};
use tests::guests::probe::bindings::test::probe::probe as guest;
use tests::guests::probe::{Append, Read};
use tests::{
    Exit, Ledger, Reached, SKEW, Sim, Verb, app, each_seed, host, kernel, locket, placed, probing,
    with_apps,
};
use tokio_util::task::AbortOnDropHandle;

/// A topic used by the tests. The operator uses every topic, and an app that is connected for this
/// topic declares it.
const NOTES: TopicName = TopicName::from_static("test.notes.v1");

/// The `topics` table of a `component.toml` that declares [`NOTES`] with forever retention. A
/// connection must name a topic that some component declares.
const PRODUCES: &str = "\n[topics.\"test.notes.v1\"]\nretention = \"forever\"\n";

/// A second topic like [`NOTES`].
const OTHER: TopicName = TopicName::from_static("test.other.v1");

/// The time the database takes to begin once its host has a declaration.
const BEGUN: Duration = Duration::from_secs(30);

/// The number of appends sent while a fold is resumed, one every [`BETWEEN`].
const APPENDS: u64 = 8;

/// The time between two appends while a fold is resumed. It is half the period of the topic that
/// keeps one event, so some events expire before the fold resumes.
const BETWEEN: Duration = Duration::from_secs(30);

/// The interfaces of `locket:database` of an app that reads [`NOTES`].
const READS: &[&str] = &["read"];

/// The interfaces of `locket:database` of an app that reads and writes [`NOTES`].
const WRITES: &[&str] = &["read", "write"];

/// Returns the `component.toml` of a probe connected for [`NOTES`] with each of `interfaces`, and
/// declaring `produced`, the TOML of its `topics` table, if not empty.
fn noting(interfaces: &[&str], produced: &str) -> String {
    let connect = interfaces.iter();
    let connect = connect.map(|interface| format!("\"database/{interface}\" = [\"{NOTES}\"]\n"));
    probing(&(connect.collect::<String>() + produced))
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
        key: Some(key.to_owned()),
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
async fn notes(sim: &Sim) -> Vec<(Option<String>, Option<Vec<u8>>)> {
    let records = sim.records(&NOTES).await.into_iter();
    records.map(|record| (record.key, record.value)).collect()
}

#[test]
fn every_acknowledged_append_is_stored_once_in_order() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let ledgers = [OPERATOR, GUEST].map(|site| sim.ledger(&site));
        let faults = sim.faults(&[OPERATOR, GUEST, CLOUD]);
        tokio::time::sleep(Duration::from_secs(60)).await;
        faults.end().await;
        for ledger in ledgers {
            sim.assert_ledger(ledger).await;
        }
        sim.count(&[Reached::PrimaryStoppedMidAppend, Reached::AppendFailed]);
    });
}

#[test]
fn conditional_appends_from_two_sites_form_one_history_under_faults() {
    each_seed(async || {
        let writes = noting(WRITES, PRODUCES);
        let sim = Sim::builder(with_apps(locket(), &[("writer", GUEST)]))
            .app("github:test/writer", "probe", &writes)
            .start()
            .await;
        let sites = [OPERATOR, GUEST];
        let history = sim.history(&NOTES, &sites, &Name::from_static("writer"));
        let faults = sim.faults(&[OPERATOR, GUEST, CLOUD]);
        tokio::time::sleep(Duration::from_secs(60)).await;
        faults.end().await;
        sim.assert_history(history).await;
        sim.count(&[Reached::PrimaryStoppedMidAppend, Reached::AppendFailed]);
    });
}

#[test]
fn a_write_on_another_host_is_appended_by_the_databases_host() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let lines = sim.component(&kernel(GUEST)).topic::<Diagnostic>();
        let forwarded = line("forwarded");
        let offset = lines.publish(&forwarded).await.expect("acknowledged");
        let mut stored = sim.records(&Diagnostic::TOPIC).await.into_iter();
        let stored = stored
            .find(|record| record.offset == offset)
            .expect("stored");
        let stored = stored.decode::<Diagnostic>().expect("a line");
        let author = schema::Principal::Component(kernel(GUEST));
        assert_eq!((stored.author, stored.value), (author, Some(forwarded)));
    });
}

#[test]
fn a_subscription_resumes_after_the_database_stops_without_repeating() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let ledger = sim.ledger(&OPERATOR);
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
        for lost in [CLOUD, GUEST, CLOUD] {
            tokio::time::sleep(Duration::from_secs(5)).await;
            sim.host(&lost).stop().await;
            tokio::time::sleep(Duration::from_secs(15)).await;
            sim.host(&lost).start().await;
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
        let acknowledged = ledger.stop();
        assert!(
            !acknowledged.counts.is_empty(),
            "the database acknowledged appends"
        );
        let counts = |read: &[Record]| acknowledged.found(read);
        let all = acknowledged.counts.len();
        sim.until(async || (counts(&read.lock()).len() == all).then_some(()))
            .await;
        let read = read.lock().clone();
        let offsets: Vec<Offset> = read.iter().map(|record| record.offset).collect();
        assert!(
            offsets.windows(2).all(|two| two[0] < two[1]),
            "no item is repeated"
        );
        assert_eq!(counts(&read), acknowledged.counts);
    });
}

#[test]
fn a_read_sees_every_acknowledged_append() {
    each_seed(async || {
        let sim = Sim::builder(with_apps(locket(), &[("near", CLOUD), ("far", GUEST)]))
            .app("github:test/near", "probe", &noting(&[], PRODUCES))
            .app("github:test/far", "probe", &noting(WRITES, ""))
            .start()
            .await;
        let (near, far) = (placed("near", CLOUD), placed("far", GUEST));
        for (value, (a, b)) in [(1, (&far, &near)), (2, (&near, &far))] {
            let writer = sim.component(a).database();
            let put = note("a", Some(vec![value]));
            let appended = writer.append(&NOTES, vec![put]).await;
            let appended = appended.expect("acknowledged");
            let offset = appended.expect("no conflict");
            let reader = sim.component(b).database();
            let items = Subscription::new(&reader, &NOTES, Some("a"), Start::Newest).await;
            let mut table = Table::<u8>::default();
            let changed = items.expect("admitted").changed(&mut table).await;
            changed.expect("the database answers");
            let newest = table.get("a").map(|record| (record.offset, record.value));
            assert_eq!(newest, Some((offset, Some(value))));
        }
    });
}

#[test]
fn a_conflict_names_the_keys_newest_offset() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let log = sim.operator().database();
        let put = || note("a", Some(vec![1]));
        let append = async |put| log.append(&NOTES, vec![put]).await.expect("appended");
        let read = append(put()).await.expect("no conflict");
        let newer = append(put()).await.expect("no conflict");
        let stale = append(put().expected(Expected::Newest(read))).await;
        let conflict = Conflict {
            index: 0,
            newest: Some(newer),
        };
        assert_eq!(stale, Err(conflict));
        let created = append(note("b", Some(vec![1])).expected(Expected::Absent)).await;
        assert_matches!(created, Ok(_), "a key with no value is expected absent");
    });
}

#[test]
fn a_subscription_after_an_offset_begins_with_the_events_after_it() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let log = sim.operator().database();
        let append = async |put| log.append(&NOTES, vec![put]).await.expect("appended");
        let first = append(note("a", Some(vec![1]))).await.expect("no conflict");
        let second = append(note("b", Some(vec![2]))).await.expect("no conflict");
        let items = log.subscribe(&NOTES, None, Start::After(first)).await;
        let mut items = items.expect("admitted");
        let item = items.next().await.expect("an item").expect("admitted");
        assert_matches!(item, Item::Event(record) if record.offset == second);
        let item = items.next().await.expect("an item").expect("admitted");
        assert_matches!(item, Item::Bookmark(_));
    });
}

#[test]
fn a_batch_is_appended_whole_or_not_at_all() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let log = sim.operator().database();
        let b = || note("b", Some(vec![1]));
        let appended = log.append(&NOTES, vec![b()]).await.expect("appended");
        appended.expect("no conflict");
        let before = sim.records(&NOTES).await;
        let batch = log
            .append(
                &NOTES,
                vec![note("a", Some(vec![1])), b().expected(Expected::Absent)],
            )
            .await;
        assert_matches!(batch, Ok(Err(Conflict { index: 1, .. })));
        assert_eq!(sim.records(&NOTES).await, before);
    });
}

/// Returns whether `error` is that `author` is not connected to the database for a call of
/// `interface`.
fn withheld(error: &database::Error, author: &schema::Principal, interface: &Interface) -> bool {
    let unconnected = format!("`{interface}` is not connected to `database`");
    matches!(
        error,
        database::Error::Refused(database::Refused::Denied { author: denied, refused })
            if denied == author && refused.to_string().starts_with(&unconnected)
    )
}

#[test]
fn a_topic_is_read_and_written_only_as_connected() {
    each_seed(async || {
        let apps = ["owner", "reader", "writer", "neither"].map(|app| (app, CLOUD));
        let sim = Sim::builder(with_apps(locket(), &apps))
            .app("github:test/reader", "probe", &noting(READS, ""))
            .app("github:test/writer", "probe", &noting(&["write"], ""))
            .app("github:test/owner", "probe", &noting(&[], PRODUCES))
            .app("github:test/neither", "probe", &probing(""))
            .start()
            .await;
        for (name, reads, writes) in [
            ("reader", true, false),
            ("writer", false, true),
            ("owner", true, true),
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
            match log.append(&NOTES, vec![note("a", Some(vec![1]))]).await {
                Ok(_) => assert!(writes, "{name} wrote"),
                Err(error) if withheld(&error, &author, &WRITE) => {
                    assert!(!writes, "{name} did not write");
                }
                Err(error) => panic!("{name}: {error}"),
            }
            match log.subscribe(&NOTES, None, Start::Newest).await {
                Ok(_) => assert!(reads, "{name} read"),
                Err(error) if withheld(&error, &author, &READ) => {
                    assert!(!reads, "{name} did not read");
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
        let appended = log.append(&NOTES, vec![one, two]).await.expect("appended");
        appended.expect("no conflict");
        let newest = async || {
            let items = Subscription::new(&log, &NOTES, Some("a"), Start::Newest).await;
            let mut items = items.expect("admitted");
            let mut table = Table::<u8>::default();
            items.changed(&mut table).await.expect("admitted");
            table.get("a").map(|record| record.value)
        };
        assert_eq!(newest().await, Some(Some(2)));
        let removed = log
            .append(&NOTES, vec![note("a", None)])
            .await
            .expect("appended");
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
fn an_event_with_no_key_has_none() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let line = line("a line");
        let diagnostics = sim.operator().topic::<Diagnostic>();
        let offset = diagnostics.publish(&line).await.expect("appended");
        let newest = diagnostics.newest().await.expect("the database answers");
        let newest = newest.map(|record| (record.offset, record.key, record.value));
        assert_eq!(newest, Some((offset, None, Some(line))));
    });
}

#[test]
fn offsets_are_one_sequence_across_topics() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let log = sim.operator().database();
        let append = async |topic: &TopicName| {
            let appended = log.append(topic, vec![note("a", Some(vec![1]))]).await;
            appended.expect("appended").expect("no conflict")
        };
        let first = append(&NOTES).await;
        append(&OTHER).await;
        append(&NOTES).await;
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
        let writes = noting(WRITES, PRODUCES);
        let sim = Sim::builder(with_apps(locket(), &[("writer", CLOUD)]))
            .app("github:test/writer", "probe", &writes)
            .start()
            .await;
        let writer = placed("writer", CLOUD);
        let log = sim.component(&writer).database();
        let primary = sim.host(&CLOUD);
        let before = primary.now().as_millis();
        let appended = log.append(&NOTES, vec![note("a", Some(vec![1]))]).await;
        appended.expect("appended").expect("no conflict");
        let after = primary.now().as_millis();
        tokio::time::sleep(Duration::from_secs(60)).await;
        let appended = log
            .append(&NOTES, vec![note("a", Some(vec![1]))])
            .await
            .expect("appended");
        appended.expect("no conflict");
        let records = sim.records(&NOTES).await;
        let authors: Vec<_> = records.iter().map(|record| record.author.clone()).collect();
        let author = schema::Principal::Component(writer);
        assert_eq!(authors, [author.clone(), author]);
        let (first, second) = (records[0].time, records[1].time);
        assert!((before..=after).contains(&u128::from(first)), "{first}");
        assert!(
            (60_000..61_000).contains(&(second - first)),
            "{first} then {second}"
        );
    });
}

#[test]
fn a_subscription_yields_the_stored_events_then_a_bookmark_then_each_batch() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let log = sim.operator().database();
        let put = || note("a", Some(vec![1]));
        let appended = log.append(&NOTES, vec![put(), put()]).await;
        let appended = appended.expect("appended").expect("no conflict");
        let items = log.subscribe(&NOTES, None, Start::All).await;
        let mut items = items.expect("admitted");
        let mut offset = async || match items.next().await.expect("an item").expect("admitted") {
            Item::Event(record) => Ok(record.offset),
            Item::Bookmark(offset) => Err(offset >= appended.next()),
        };
        let first = [offset().await, offset().await, offset().await];
        assert_eq!(first, [Ok(appended), Ok(appended.next()), Err(true)]);
        let appended = log.append(&NOTES, vec![put()]).await;
        let appended = appended.expect("appended").expect("no conflict");
        assert_eq!([offset().await, offset().await], [Ok(appended), Err(true)]);
    });
}

#[test]
fn a_subscription_yields_a_backlog_of_many_pages_in_order_then_a_bookmark() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let log = sim.operator().database();
        let mut appended = Vec::new();
        for _ in 0..4 {
            let batch = (0..200).map(|_| note("a", Some(vec![1]))).collect();
            let first = log.append(&NOTES, batch).await.expect("appended");
            let first = u64::from(first.expect("no conflict"));
            appended.extend((first..first + 200).map(Offset::from));
        }
        let mut items = (log.subscribe(&NOTES, None, Start::All).await).expect("admitted");
        let mut read = Vec::new();
        let bookmark = loop {
            match items.next().await.expect("an item").expect("admitted") {
                Item::Event(record) => read.push(record.offset),
                Item::Bookmark(bookmark) => break bookmark,
            }
        };
        assert_eq!(read, appended);
        assert!(
            bookmark >= appended[799],
            "the bookmark follows the backlog"
        );
    });
}

#[test]
fn a_backlog_read_while_its_key_is_rewritten_folds_to_the_value_at_the_first_bookmark() {
    each_seed(async || {
        let compacted = format!("\n[topics.\"{NOTES}\"]\ncompact = true\n");
        let sim = Sim::builder(with_apps(locket(), &[("reader", CLOUD)]))
            .app("github:test/reader", "probe", &noting(READS, &compacted))
            .start()
            .await;
        let log = sim.operator().database();
        let appended = async |batch: Vec<Put<Contents>>| {
            let appended = log.append(&NOTES, batch).await.expect("appended");
            appended.expect("no conflict")
        };
        for batch in 0..8 {
            let puts = (0..256).map(|put| note(&format!("{batch}.{put}"), Some(vec![0; 1024])));
            appended(puts.collect()).await;
        }
        appended(vec![note("rewritten", Some(vec![1]))]).await;
        let mut items = (log.subscribe(&NOTES, None, Start::All).await).expect("admitted");
        let first = items.next().await.expect("an item").expect("admitted");
        assert_matches!(first, Item::Event(_));
        appended(vec![note("rewritten", Some(vec![2]))]).await;
        let mut rewritten = None;
        loop {
            match items.next().await.expect("an item").expect("admitted") {
                Item::Event(record) if record.key.as_deref() == Some("rewritten") => {
                    rewritten = record.value;
                }
                Item::Event(_) => {}
                Item::Bookmark(_) => break,
            }
        }
        assert_eq!(rewritten, Some(vec![1]));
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
            let reads = noting(READS, &format!("\n[topics.\"{NOTES}\"]\n{keep}\n"));
            let sim = Sim::builder(with_apps(locket(), &[("reader", GUEST)]))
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
                let appended = log.append(&NOTES, vec![note(key, value)]).await;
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
                rows.map(|(key, record)| (key.map(str::to_owned), record.clone()))
                    .collect()
            };
            assert_eq!(rows(&folded), rows(&whole), "{keep}");
        }
    });
}

#[test]
fn a_subscription_ends_rejected_once_its_connection_is_withdrawn() {
    each_seed(async || {
        let reads = noting(READS, PRODUCES);
        let sim = Sim::builder(with_apps(locket(), &[("reader", CLOUD)]))
            .app("github:test/reader", "probe", &reads)
            .app("github:test/unread", "probe", &probing(""))
            .start()
            .await;
        let reader = placed("reader", CLOUD);
        let items = sim.component(&reader).database();
        let items = items.subscribe(&NOTES, None, Start::All).await;
        let mut items = items.expect("admitted");
        assert_matches!(items.next().await, Some(Ok(Item::Bookmark(_))));
        sim.lock("reader", "github:test/unread");
        sim.configure(|locket| {
            locket
                .apps
                .get_mut("reader")
                .expect("the app")
                .connect
                .clear()
        });
        sim.deploy().await;
        let author = schema::Principal::Component(reader);
        assert_matches!(
            items.next().await,
            Some(Err(error)) if withheld(&error, &author, &READ)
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
        let appended = log.append(&NOTES, vec![note("a", Some(vec![7]))]).await;
        let appended = appended.expect("appended").expect("no conflict");
        notes.reach(&mut table, appended).await.expect("admitted");
        let folded = table.get("a").map(|record| (record.offset, record.value));
        assert_eq!(folded, Some((appended, Some(7))));
    });
}

#[test]
fn a_period_topic_drops_events_older_than_its_period_and_removes_their_keys() {
    each_seed(async || {
        let produces = probing(&format!("\n[topics.\"{NOTES}\"]\nretention = \"300s\"\n"));
        let sim = Sim::builder(with_apps(locket(), &[("notes", CLOUD)]))
            .app("github:test/notes", "probe", &produces)
            .start()
            .await;
        let log = sim.operator().database();
        let old = log.append(&NOTES, vec![note("old", Some(vec![1]))]).await;
        old.expect("appended").expect("no conflict");
        tokio::time::sleep(Duration::from_secs(200)).await;
        let new = log.append(&NOTES, vec![note("new", Some(vec![1]))]).await;
        new.expect("appended").expect("no conflict");
        tokio::time::sleep(Duration::from_secs(220)).await;
        let kept = [
            (Some("new".to_owned()), Some(vec![1])),
            (Some("old".to_owned()), None),
        ];
        assert_eq!(notes(&sim).await, kept);
    });
}

#[test]
fn a_forever_topic_keeps_every_event() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        for _ in 0..3 {
            sim.change(&GUEST);
            sim.deploy().await;
        }
        let locket = schema::test::root(sim.seed()).child(&schema::test::LOCKET);
        let records = sim.records(&Envelope::TOPIC).await.into_iter();
        let serials: Vec<u64> = records
            .map(|record| {
                let envelope = record.decode::<Envelope>().expect("an envelope").value;
                let envelope = envelope.expect("a declaration is published");
                envelope.verify(&locket.id()).expect("the locket signed it");
                envelope.serial
            })
            .collect();
        assert_eq!(serials, [1, 2, 3, 4]);
    });
}

#[test]
fn the_database_answers_once_the_first_declaration_exists() {
    each_seed(async || {
        let sim = Sim::builder(locket()).undeclared().start().await;
        let status = sim.component(&kernel(GUEST)).topic::<Status>();
        let unanswered = tokio::time::timeout(BEGUN, status.get(&GUEST)).await;
        assert!(unanswered.is_err(), "no database answers within {BEGUN:?}");
        sim.deploy().await;
        assert_matches!(status.get(&GUEST).await, Ok(Some(_)));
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
            tokio::time::timeout(BEGUN, member.get(&guest)),
            tokio::time::timeout(BEGUN, stranger.get(&guest)),
        );
        assert_matches!(member, Ok(Ok(Some(_))), "a member is answered");
        assert!(
            stranger.is_err(),
            "no member answers a stranger within {BEGUN:?}"
        );
    });
}

/// Returns `put`, which has no body, as a client appends it.
fn sent(put: &Put<()>) -> Put<Contents> {
    put.clone().map_body(|()| contents(b""))
}

/// Asserts that the database appends `put` to `topic` with `author` as its author.
async fn written(sim: &Sim, author: &Placement, topic: &TopicName, put: Put<()>) {
    let appended = sim
        .component(author)
        .database()
        .append(topic, vec![sent(&put)])
        .await;
    assert_matches!(appended, Ok(Ok(_)), "{author:?} writes `{:?}`", put.key);
}

/// Asserts that the database refuses `put` to `topic` from `author`, which is connected to write
/// the topic, because the topic does not take the key from its host, or it has no host.
async fn denied(sim: &Sim, author: &Placement, topic: &TopicName, put: Put<()>) {
    let principal = schema::Principal::Component(author.clone());
    match sim
        .component(author)
        .database()
        .append(topic, vec![sent(&put)])
        .await
    {
        Err(database::Error::Refused(database::Refused::Untaken {
            author: denied,
            topic: named,
        })) => {
            assert_eq!((&denied, &named), (&principal, topic));
        }
        appended => panic!("{principal} wrote `{:?}`: {appended:?}", put.key),
    }
}

/// Asserts that the database refuses `put` to `topic` from `author`, which is not connected to
/// write the topic.
async fn unconnected(sim: &Sim, author: &Placement, topic: &TopicName, put: Put<()>) {
    let principal = schema::Principal::Component(author.clone());
    let database = sim.component(author).database();
    match database.append(topic, vec![sent(&put)]).await {
        Err(error) if withheld(&error, &principal, &WRITE) => {}
        appended => panic!("{principal} wrote `{:?}`: {appended:?}", put.key),
    }
}

#[test]
fn a_hosts_component_cannot_write_another_hosts_status() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let guest = kernel(GUEST);
        let declaration = sim.declaration();
        let status = |host: &Name| Put::set(&schema::test::status(&declaration, host));
        denied(&sim, &guest, &Status::TOPIC, status(&CLOUD)).await;
        written(&sim, &guest, &Status::TOPIC, status(&GUEST)).await;
    });
}

#[test]
fn a_hosts_component_cannot_write_another_hosts_switch() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let guest = placed("nixos", GUEST);
        let serial = sim.declaration().serial;
        let switch = |host: Name| {
            Put::set(&Switch {
                host,
                serial,
                system: None,
                stage: Stage::Done(Err(SwitchError::Unconfirmed)),
            })
        };
        denied(&sim, &guest, &Switch::TOPIC, switch(CLOUD)).await;
        written(&sim, &guest, &Switch::TOPIC, switch(GUEST)).await;
    });
}

#[test]
fn a_build_and_a_certificate_are_written_by_the_component_connected_for_each_alone() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let (edge, builder) = (placed("edge", CLOUD), placed("builder", GUEST));
        let declaration = sim.declaration();
        let system = declaration.hosts[&CLOUD].system.as_ref().expect("a system");
        let build = Put::set(&Build {
            derivation: system.derivation.path.clone(),
            serial: declaration.serial,
            stage: BuildStage::Done(Err(BuildError::Rejected(String::from("failed")))),
        });
        let certificate = Put::set(&Certificate {
            name: HOSTNAME,
            chain: String::from("-----BEGIN CERTIFICATE-----"),
        });
        unconnected(&sim, &edge, &Build::TOPIC, build.clone()).await;
        written(&sim, &builder, &Build::TOPIC, build).await;
        unconnected(&sim, &builder, &Certificate::TOPIC, certificate.clone()).await;
        written(&sim, &edge, &Certificate::TOPIC, certificate).await;
    });
}

/// Returns `edge` at the operator's site, which the command runs.
fn operators_edge() -> Placement {
    Placement {
        component: Name::from_static("edge"),
        site: Site::Operator,
    }
}

#[test]
fn a_component_at_the_operators_site_reads_as_it_is_connected() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let edge = sim.component(&operators_edge()).database();
        let read = edge.subscribe(&Certificate::TOPIC, None, Start::All).await;
        assert_matches!(read, Ok(_));
        let author = schema::Principal::Component(operators_edge());
        let refused = edge.subscribe(&Switch::TOPIC, None, Start::All).await;
        assert_matches!(
            refused,
            Err(error) if withheld(&error, &author, &READ)
        );
    });
}

#[test]
fn a_component_at_the_operators_site_writes_no_hosts_key() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let kernel = Placement {
            component: KERNEL,
            site: Site::Operator,
        };
        let status = Put::set(&schema::test::status(&sim.declaration(), &CLOUD));
        denied(&sim, &kernel, &Status::TOPIC, status).await;
    });
}

/// A body.
const OLD: &[u8] = b"content";

/// Another body, of the same length as [`OLD`].
const NEW: &[u8] = b"changed";

/// Starts `locket` with the app `probe` on `host`, which declares, reads and writes [`NOTES`], and
/// the app `stranger` beside it, connected for nothing. Returns the simulation and the probe.
async fn probed(locket: Locket, host: Name) -> (Sim, Placement) {
    let sim = Sim::builder(with_apps(
        locket,
        &[("stranger", host.clone())],
    ))
    .probe(&host, &noting(WRITES, PRODUCES))
    .app("github:test/stranger", "probe", &probing(""))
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
        topic: NOTES.to_string(),
        hash: Hash::of(bytes).0.to_vec(),
    }
}

/// Returns each body that `host` keeps, by its name in the store: `bodies/<hash>`.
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
    let name = format!("bodies/{}", Hash::of(bytes));
    kept(sim, host).await.contains(&name)
}

#[test]
fn an_event_names_its_body_by_hash_and_size() {
    each_seed(async || {
        let (sim, probe) = probed(locket(), CLOUD).await;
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
        assert_eq!(records, [(Some("a".to_owned()), author, Some(body))]);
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
        let (sim, probe) = probed(locket(), CLOUD).await;
        let appended = sim.operator().call(&probe, attach("a", OLD)).await;
        assert_matches!(appended, Ok(Ok(_)));
        assert!(keeps(&sim, &CLOUD, OLD).await, "cloud keeps the body");
        let path = object_store::path::Path::from(format!("bodies/{}", Hash::of(OLD)));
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
fn a_body_damaged_while_the_database_was_stopped_is_refused() {
    each_seed(async || {
        use object_store::ObjectStoreExt as _;
        let (sim, probe) = probed(locket(), CLOUD).await;
        let appended = sim.operator().call(&probe, attach("a", OLD)).await;
        assert_matches!(appended, Ok(Ok(_)));
        let cloud = sim.host(&CLOUD);
        cloud.stop().await;
        let path = object_store::path::Path::from(format!("bodies/{}", Hash::of(OLD)));
        let kept = cloud.bodies().get(&path).await.expect("the body");
        let mut body = kept.bytes().await.expect("its bytes").to_vec();
        body[0] ^= 0xff;
        let written = cloud.bodies().put(&path, body.into()).await;
        written.expect("the body is written");
        cloud.start().await;
        assert_matches!(sim.operator().call(&probe, read(OLD)).await, Ok(Err(_)));
    });
}

#[test]
fn an_unfinished_body_appends_nothing() {
    each_seed(async || {
        let (sim, probe) = probed(locket(), CLOUD).await;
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
fn a_body_appends_however_long_its_transfer_takes_while_its_bytes_keep_flowing() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let chunks = futures::stream::iter(0..9_u8).then(async |chunk| {
            tokio::time::sleep(Duration::from_secs(10)).await;
            Ok(Bytes::from(vec![chunk]))
        });
        let put = Put {
            body: Some(chunks.boxed()),
            ..note("a", Some(vec![1]))
        };
        let appended = sim.operator().database().append(&NOTES, vec![put]).await;
        assert_matches!(appended, Ok(Ok(_)), "a body sent over 90 seconds appends");
    });
}

#[test]
fn a_body_is_read_only_through_an_event_its_reader_may_read() {
    each_seed(async || {
        let (sim, probe) = probed(locket(), CLOUD).await;
        let appended = sim.operator().call(&probe, attach("a", OLD)).await;
        assert_matches!(appended, Ok(Ok(_)));
        let stranger = placed("stranger", CLOUD);
        assert_matches!(sim.operator().call(&stranger, read(OLD)).await, Ok(Err(_)));
        let unnamed = sim.operator().call(&probe, read(NEW)).await;
        assert_matches!(unnamed, Ok(Err(_)));
        let operator = sim.operator().database();
        let read = operator
            .read(&NOTES, &Hash::of(OLD))
            .await
            .expect("the operator reads every topic");
        let bytes: Vec<Bytes> = read.map(|chunk| chunk.expect("whole")).collect().await;
        assert_eq!(bytes.concat(), OLD);
    });
}

#[test]
fn a_host_without_the_database_keeps_no_body() {
    each_seed(async || {
        let (sim, probe) = probed(locket(), GUEST).await;
        let appended = sim.operator().call(&probe, attach("a", OLD)).await;
        assert_matches!(appended, Ok(Ok(_)));
        let kept = (
            keeps(&sim, &CLOUD, OLD).await,
            keeps(&sim, &GUEST, OLD).await,
        );
        assert_eq!(kept, (true, false));
        assert_eq!(
            sim.operator().call(&probe, read(OLD)).await,
            Ok(Ok(OLD.to_vec()))
        );
    });
}

#[test]
fn a_body_named_twice_is_kept_once() {
    each_seed(async || {
        let (sim, probe) = probed(locket(), CLOUD).await;
        let before = kept(&sim, &CLOUD).await.len();
        for key in ["a", "b"] {
            let appended = sim.operator().call(&probe, attach(key, OLD)).await;
            assert_matches!(appended, Ok(Ok(_)));
        }
        assert_eq!(kept(&sim, &CLOUD).await.len(), before + 1);
    });
}

