//! The log: a total order of events, stored by a majority of the `log` hosts. Each event is
//! stamped with its author and the log's time, is read through a single subscription, and is
//! kept according to its topic's retention.

use std::assert_matches;
use std::time::Duration;

use futures::StreamExt as _;
use log::{Put, Start, When};
use schema::certificate::{Certificate, Order, OrderStage};
use schema::declaration::{Mode, Signed};
use schema::kernel::{Diagnostic, Status};
use schema::log::{Conflict, Item, Log as _, Subscription, Table};
use schema::native;
use schema::nix::{Build, BuildError, BuildStage, Stage, Switch, SwitchError};
use schema::test::{CLOUD, GUEST, HOSTNAME};
use schema::{Event as _, Name, Placement, TopicName};
use tests::guests::test::probe::probe::Append;
use tests::{EPOCH, LOCKET, Sim, each_seed};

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

/// The time a log's hosts take to converge on a declaration's membership and elect a leader. It
/// is well above openraft's election timeout.
const ELECTED: Duration = Duration::from_secs(30);

/// The maximum size of an event's value, as specified by `locket:log`: 1 MiB.
const VALUE: usize = 1 << 20;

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

/// Returns the `locket.toml` of the canonical locket with each of `apps`, given as its name, its
/// flake `github:test/<source>`, and its hosts as TOML.
fn with_apps(apps: &[(&str, &str, &str)]) -> String {
    let apps = apps.iter().map(|(name, source, hosts)| {
        format!(
            "\n[apps.{name}]\nsource = \"github:test/{source}\"\nhosts = {hosts}\nhostnames = []\n"
        )
    });
    let apps: String = apps.collect();
    format!("{LOCKET}{apps}")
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
fn note(key: &str, value: Option<Vec<u8>>) -> Put {
    Put {
        topic: NOTES,
        key: key.to_owned(),
        value,
        when: None,
    }
}

/// Returns each key of [`NOTES`] with its value, in log order.
async fn notes(sim: &Sim) -> Vec<(String, Option<Vec<u8>>)> {
    let records = sim.records(&NOTES).await.into_iter();
    records.map(|record| (record.key, record.value)).collect()
}

#[test]
fn every_acknowledged_append_is_held_once_in_order() {
    each_seed(async || {
        let sim = Sim::new(LOGS).await;
        let ledger = sim.ledger();
        let faults = sim.faults(&[GUEST, CLOUD, STORE]);
        tokio::time::sleep(Duration::from_secs(60)).await;
        faults.end().await;
        sim.held(ledger).await;
    });
}

#[test]
fn a_log_host_lost_loses_nothing() {
    each_seed(async || {
        let sim = Sim::new(LOGS).await;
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
fn every_host_reads_one_order() {
    each_seed(async || {
        let sim = Sim::new(LOGS).await;
        let ledger = sim.ledger();
        let faults = sim.faults(&[GUEST, CLOUD, STORE]);
        tokio::time::sleep(Duration::from_secs(30)).await;
        faults.end().await;
        drop(ledger);
        tokio::time::sleep(Duration::from_secs(10)).await;
        let mut orders = Vec::new();
        for host in [GUEST, CLOUD, STORE] {
            let log = sim.component(&kernel(host)).log();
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
        let sim = Sim::new(LOGS).await;
        for (a, b) in [(GUEST, CLOUD), (CLOUD, STORE), (STORE, GUEST)] {
            let line = line(b.as_str());
            let lines = sim.component(&kernel(a)).log().topic::<Diagnostic>();
            let offset = lines.publish(&line).await.expect("acknowledged");
            let newest = sim.component(&kernel(b)).log().topic::<Diagnostic>();
            let newest = newest.newest().await.expect("the log answers");
            let newest = newest.map(|record| (record.offset, record.value));
            assert_eq!(newest, Some((offset, Some(line))));
        }
    });
}

#[test]
fn a_conflict_names_the_keys_newest_offset() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let log = sim.operator().log();
        let put = note("a", Some(vec![1]));
        let append = async |put: Put| log.append(vec![put]).await.expect("appended");
        let read = append(put.clone()).await.expect("no conflict");
        let newer = append(put.clone()).await.expect("no conflict");
        let stale = append(put.when(When::At(read))).await;
        assert_eq!(
            stale,
            Err(Conflict {
                index: 0,
                newest: Some(newer)
            })
        );
    });
}

#[test]
fn a_batch_is_appended_whole_or_not_at_all() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let log = sim.operator().log();
        let (a, b) = (note("a", Some(vec![1])), note("b", Some(vec![1])));
        let appended = log.append(vec![b.clone()]).await.expect("appended");
        appended.expect("no conflict");
        let before = sim.records(&NOTES).await;
        let batch = log.append(vec![a, b.when(When::Absent)]).await;
        assert_matches!(batch, Ok(Err(Conflict { index: 1, .. })));
        assert_eq!(sim.records(&NOTES).await, before);
    });
}

#[test]
fn a_topic_is_read_and_written_only_as_granted() {
    each_seed(async || {
        let cloud = r#"["cloud"]"#;
        let apps = [
            ("reader", "reader", cloud),
            ("writer", "writer", cloud),
            ("neither", "neither", cloud),
        ];
        let sim = Sim::builder(&with_apps(&apps))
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
            };
            let appended = sim.operator().call(&probe, append).await;
            assert_eq!(appended.is_ok(), writes, "{name}: {appended:?}");
            let author = schema::Principal::Component(probe.clone());
            let log = sim.component(&probe).log();
            match log.append(vec![note("a", Some(vec![1]))]).await {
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
    });
}

#[test]
fn a_keys_newest_event_is_its_value_and_a_removal_unbinds_it() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let log = sim.operator().log();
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
        let sim = Sim::new(LOCKET).await;
        let line = line("a line");
        let diagnostics = sim.operator().log().topic::<Diagnostic>();
        let offset = diagnostics.publish(&line).await.expect("appended");
        let newest = diagnostics.newest().await.expect("the log answers");
        let newest = newest.map(|record| (record.offset, record.key, record.value));
        assert_eq!(newest, Some((offset, String::new(), Some(line))));
    });
}

#[test]
fn offsets_are_one_sequence_across_topics() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let note = note("a", Some(vec![1]));
        let other = Put {
            topic: OTHER,
            ..note.clone()
        };
        let log = sim.operator().log();
        let first = log.append(vec![note.clone(), other, note]).await;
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
fn each_event_is_stamped_with_its_author_and_the_logs_time() {
    each_seed(async || {
        let writes = granted(&[(&NOTES, Mode::Write)], STATED);
        let sim = Sim::builder(&with_apps(&[("writer", "writer", r#"["cloud"]"#)]))
            .app("github:test/writer", "web", &writes)
            .start()
            .await;
        let writer = placed("writer", CLOUD);
        let log = sim.component(&writer).log();
        let put = note("a", Some(vec![1]));
        let appended = log.append(vec![put.clone()]).await.expect("appended");
        appended.expect("no conflict");
        tokio::time::sleep(Duration::from_secs(60)).await;
        let appended = log.append(vec![put]).await.expect("appended");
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
        let sim = Sim::new(LOCKET).await;
        let log = sim.operator().log();
        let put = note("a", Some(vec![1]));
        let held = log.append(vec![put.clone(), put.clone()]).await;
        let held = held.expect("appended").expect("no conflict");
        let items = log.subscribe(&NOTES, None, Start::All).await;
        let mut items = items.expect("admitted");
        let mut offset = async || match items.next().await.expect("an item").expect("admitted") {
            Item::Event(record) => Ok(record.offset),
            Item::Bookmark(offset) => Err(offset >= held.next().next()),
        };
        let stood = [offset().await, offset().await, offset().await];
        assert_eq!(stood, [Ok(held), Ok(held.next()), Err(true)]);
        let appended = log.append(vec![put]).await;
        let appended = appended.expect("appended").expect("no conflict");
        assert_eq!([offset().await, offset().await], [Ok(appended), Err(true)]);
    });
}

#[test]
fn a_newest_subscription_never_yields_an_event_its_batch_replaces() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let log = sim.operator().log();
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
            let sim = Sim::builder(&with_apps(&[("reader", "reader", r#"["guest"]"#)]))
                .app("github:test/reader", "probe", &reads)
                .start()
                .await;
            let log = sim.operator().log();
            let reading = sim.component(&placed("reader", GUEST)).log();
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
fn a_subscription_outlasts_the_loss_of_a_log_host_without_a_repeat() {
    each_seed(async || {
        let sim = Sim::new(LOGS).await;
        let log = sim.operator().log();
        let items = log.subscribe(&Diagnostic::TOPIC, None, Start::All).await;
        let mut items = items.expect("admitted");
        let mut read = Vec::new();
        for (lost, writer) in [(GUEST, CLOUD), (CLOUD, STORE), (STORE, GUEST)] {
            let lost = sim.host(&lost);
            lost.stop().await;
            tokio::time::sleep(ELECTED).await;
            let lines = sim.component(&kernel(writer)).log().topic::<Diagnostic>();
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
        let sim = Sim::builder(&with_apps(&[("reader", "reader", r#"["cloud"]"#)]))
            .app("github:test/reader", "probe", &reads)
            .app("github:test/unread", "probe", PLAIN)
            .start()
            .await;
        let reader = placed("reader", CLOUD);
        let items = sim.component(&reader).log();
        let items = items.subscribe(&NOTES, None, Start::All).await;
        let mut items = items.expect("admitted");
        assert_matches!(items.next().await, Some(Ok(Item::Bookmark(_))));
        let withdrawn = with_apps(&[("reader", "unread", r#"["cloud"]"#)]);
        sim.write("locket.toml", &withdrawn).await;
        sim.deploy().await;
        let author = schema::Principal::Component(reader);
        assert_matches!(
            items.next().await,
            Some(Err(log::Error::PermissionDenied { author: denied, topic, how: Mode::Read }))
                if denied == author && topic == NOTES
        );
        assert_matches!(items.next().await, None);
    });
}

#[test]
fn an_append_is_folded_once_the_table_reaches_its_offset() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let log = sim.operator().log();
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
        let sim = Sim::new(LOCKET).await;
        let log = sim.operator().log();
        let put = |bytes| note("a", Some(vec![0; bytes]));
        assert_matches!(log.append(vec![put(VALUE)]).await, Ok(Ok(_)));
        assert_matches!(
            log.append(vec![put(VALUE + 1)]).await,
            Err(log::Error::Rejected(_))
        );
    });
}

/// Starts the canonical locket with an app on `cloud` that configures how [`NOTES`] keeps its
/// events with `keep`, either its `retention` or `compact = true`.
async fn keeping(keep: &str) -> Sim {
    let produces = format!("{PLAIN}\n[topics.\"{NOTES}\"]\n{keep}\n");
    Sim::builder(&with_apps(&[("notes", "notes", r#"["cloud"]"#)]))
        .app("github:test/notes", "probe", &produces)
        .start()
        .await
}

#[test]
fn a_compacted_topic_keeps_the_newest_of_each_key() {
    each_seed(async || {
        let sim = keeping("compact = true").await;
        let log = sim.operator().log();
        for (key, value) in [("a", 1), ("b", 1), ("a", 2), ("b", 2)] {
            let appended = log.append(vec![note(key, Some(vec![value]))]).await;
            appended.expect("appended").expect("no conflict");
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
        let kept = [
            ("a".to_owned(), Some(vec![2])),
            ("b".to_owned(), Some(vec![2])),
        ];
        assert_eq!(notes(&sim).await, kept);
    });
}

#[test]
fn a_period_topic_drops_events_older_than_its_period() {
    each_seed(async || {
        let sim = keeping("retention = \"60s\"").await;
        let log = sim.operator().log();
        let old = log.append(vec![note("old", Some(vec![1]))]).await;
        old.expect("appended").expect("no conflict");
        tokio::time::sleep(Duration::from_secs(180)).await;
        let new = log.append(vec![note("new", Some(vec![1]))]).await;
        new.expect("appended").expect("no conflict");
        let kept = [("old".to_owned(), None), ("new".to_owned(), Some(vec![1]))];
        assert_eq!(notes(&sim).await, kept);
    });
}

#[test]
fn a_forever_topic_keeps_every_event() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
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
fn only_the_first_declaration_begins_a_log() {
    each_seed(async || {
        let sim = Sim::builder(LOGS).undeclared().start().await;
        let status = sim.component(&kernel(GUEST)).log().topic::<Status>();
        let unanswered = tokio::time::timeout(ELECTED, status.get(&GUEST)).await;
        assert!(unanswered.is_err(), "no log answers within {ELECTED:?}");
        sim.deploy().await;
        assert_matches!(status.get(&GUEST).await, Ok(Some(_)));
    });
}

#[test]
fn the_log_hosts_are_the_declarations_log_hosts() {
    each_seed(async || {
        let sim = Sim::new(LOGS).await;
        let two = LOGS.replace(
            "[hosts.store]\nplatform = \"aarch64-linux\"\nroles = [\"log\"]",
            "[hosts.store]\nplatform = \"aarch64-linux\"\nroles = []",
        );
        assert_ne!(two, LOGS, "the store's roles are rewritten");
        sim.write("locket.toml", &two).await;
        sim.deploy().await;
        tokio::time::sleep(ELECTED).await;
        sim.host(&GUEST).stop().await;
        tokio::time::sleep(ELECTED).await;
        let cloud = sim.component(&kernel(CLOUD)).log().topic::<Diagnostic>();
        let line = line("");
        assert_matches!(cloud.publish(&line).await, Err(log::Error::Unavailable(_)));
        sim.host(&GUEST).start().await;
        sim.write("locket.toml", LOGS).await;
        sim.deploy().await;
        tokio::time::sleep(ELECTED).await;
        sim.host(&GUEST).stop().await;
        tokio::time::sleep(ELECTED).await;
        assert_matches!(cloud.publish(&line).await, Ok(_));
    });
}

#[test]
fn the_logs_protocol_is_admitted_from_members_alone() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let member = sim.component(&kernel(GUEST)).log().topic::<Status>();
        let stranger = sim.stranger().await;
        let stranger = stranger.log().topic::<Status>();
        let guest = GUEST;
        let (member, stranger) = tokio::join!(
            tokio::time::timeout(ELECTED, member.get(&guest)),
            tokio::time::timeout(ELECTED, stranger.get(&guest)),
        );
        assert_matches!(member, Ok(Ok(Some(_))), "a member is answered");
        assert!(
            stranger.is_err(),
            "no log answers a stranger within {ELECTED:?}"
        );
    });
}

/// Starts the canonical locket with a probe granted to write `topics` on `cloud`, the leader, and
/// on `guest`, and returns the probe's placement on each.
async fn writer(topics: &[TopicName]) -> (Sim, [Placement; 2]) {
    let topics: Vec<(&TopicName, Mode)> = topics.iter().map(|topic| (topic, Mode::Write)).collect();
    let sim = Sim::builder(&with_apps(&[("writer", "writer", r#"["cloud", "guest"]"#)]))
        .app("github:test/writer", "probe", &granted(&topics, ""))
        .start()
        .await;
    (sim, [placed("writer", CLOUD), placed("writer", GUEST)])
}

/// Asserts that the log appends `put` with `author` as its author.
async fn written(sim: &Sim, author: &Placement, put: Put) {
    let appended = sim.component(author).log().append(vec![put.clone()]).await;
    assert_matches!(appended, Ok(Ok(_)), "{author:?} writes `{}`", put.key);
}

/// Asserts that the log rejects `put` from `author` because of its key.
async fn denied(sim: &Sim, author: &Placement, put: Put) {
    let principal = schema::Principal::Component(author.clone());
    match sim.component(author).log().append(vec![put.clone()]).await {
        Err(log::Error::KeyDenied {
            author: denied,
            topic,
            key,
        }) => {
            assert_eq!((&denied, topic, key), (&principal, put.topic, put.key));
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
fn a_host_that_is_no_edge_cannot_publish_a_certificate_or_its_challenge() {
    each_seed(async || {
        let (sim, [cloud, guest]) = writer(&[Certificate::TOPIC, Order::TOPIC]).await;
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
    });
}
