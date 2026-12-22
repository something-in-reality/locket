//! The database: one sequence of events in topics, on one host, each with a file or none. Each
//! event is stamped with who wrote it and the database's time, is read in pages, and is kept as its
//! topic says; a file is read by its event, and verified against its hash.

use std::assert_matches;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream::BoxStream;
use kernel::Database;
use manifest::Locket;
use parking_lot::Mutex;
use schema::certificate::Certificate;
use schema::database::{
    Conflict, Database as _, Expected, File, Hash, Pages, Position, Put, Record, Start, Table,
};
use schema::declaration::{Envelope, Platform};
use schema::kernel::Status;
use schema::test::{CLOUD, GUEST, HOSTNAME};
use schema::thing::{Key, Stage, Thing, Whose};
use schema::{Caller, Error, Event as _, Name, OPERATOR, Placement, Site, TopicName};
use tests::guests::probe::bindings::test::probe::probe as guest;
use tests::guests::probe::{Append, File as ReadFile};
use tests::{PLAIN, Reached, Sim, app, each_seed, host, kernel, locket, placed, with_apps};
use tokio::time::Instant;
use tokio_util::task::AbortOnDropHandle;

/// A topic used by the tests. The operator uses every topic, and an app the topics it declares.
const NOTES: TopicName = TopicName::from_static("test.notes.v1");

/// A second topic like [`NOTES`].
const OTHER: TopicName = TopicName::from_static("test.other.v1");

/// The time the database takes to open once its host has a declaration.
const BEGUN: Duration = Duration::from_secs(30);

/// How long a read waits for an event before its page is empty.
const WAITS: Duration = Duration::from_secs(60);

/// The number of appends sent while a fold is resumed, one every [`BETWEEN`].
const APPENDS: u64 = 8;

/// The time between two appends while a fold is resumed. It is half the period of the topic that
/// keeps one event, so some events expire before the fold resumes.
const BETWEEN: Duration = Duration::from_secs(30);

/// The lines of a topic's table that keep every event of it.
const FOREVER: &str = "retention = \"forever\"";

/// The app of [`writing`].
const WRITER: Name = Name::from_static("writer");

/// A file's bytes.
const OLD: &[u8] = b"content";

/// Another file's bytes, as many as [`OLD`].
const NEW: &[u8] = b"changed";

/// The bytes of a put's file, as the kernel sends them.
type Contents = BoxStream<'static, schema::Result<Bytes>>;

/// Returns the `component.toml` of an app that declares [`NOTES`], kept as `kept`, the lines of the
/// topic's table, says.
fn noting(kept: &str) -> String {
    format!("{PLAIN}\n[topics.\"{NOTES}\"]\n{kept}\n")
}

/// Returns a locket of `cloud`, the database's host, and `guest`, which builds.
fn paired() -> Locket {
    Locket {
        hosts: BTreeMap::from([GUEST, CLOUD].map(|name| (name, host(Platform::Aarch64Linux)))),
        apps: BTreeMap::new(),
        ..locket()
    }
}

/// Starts [`paired`] with the app [`WRITER`] on `guest`, which declares [`NOTES`].
async fn writing() -> Sim {
    let mut locket = paired();
    locket.apps.insert(WRITER, app(GUEST, []));
    Sim::builder(locket)
        .app("github:test/writer", "probe", &noting(FOREVER))
        .start()
        .await
}

/// Returns a put of `value` as the newest value of `key` on [`NOTES`].
fn note(key: &str, value: Option<Vec<u8>>) -> Put<Contents> {
    Put {
        key: Some(key.to_owned()),
        value,
        file: None,
        expected: None,
    }
}

/// Appends `puts` to [`NOTES`] through `database`, and returns the position of the first.
async fn append(database: &Database, puts: Vec<Put<Contents>>) -> Position {
    let appended = database.append(&NOTES, puts, None).await;
    appended.expect("appended").expect("no conflict")
}

/// Returns the pages of [`NOTES`] from `start`, read through `database`.
fn pages(database: &Database, start: Start) -> Pages<Database> {
    Pages::new(database.clone(), NOTES, None, start)
}

/// Folds `pages` into `table` until it is at `position`.
async fn reach(pages: &mut Pages<Database>, table: &mut Table<u8>, position: Position) {
    while table.position() < position {
        let page = pages.next().await.expect("the database admits the reader");
        table.fold(page, |position, error| panic!("at {position}: {error}"));
    }
}

/// Returns each key of [`NOTES`] with its value, in the database's order.
async fn notes(sim: &Sim) -> Vec<(Option<String>, Option<Vec<u8>>)> {
    let records = sim.records(&NOTES).await.into_iter();
    records.map(|record| (record.key, record.value)).collect()
}

/// Returns the certificate of [`HOSTNAME`] whose chain is `chain`.
fn certificate(chain: &str) -> Certificate {
    Certificate {
        name: HOSTNAME,
        chain: chain.to_owned(),
    }
}

#[test]
fn every_acknowledged_append_is_stored_once_in_order() {
    each_seed(async || {
        let sim = writing().await;
        let ledgers = [OPERATOR, GUEST].map(|site| sim.ledger(&NOTES, &site, &WRITER));
        let faults = sim.faults(&[OPERATOR, GUEST, CLOUD]);
        tokio::time::sleep(Duration::from_secs(60)).await;
        faults.end().await;
        for ledger in ledgers {
            sim.assert_ledger(&NOTES, ledger).await;
        }
        sim.count(&[Reached::DatabaseStoppedMidAppend, Reached::AppendFailed]);
    });
}

#[test]
fn conditional_appends_from_two_sites_form_one_history_under_faults() {
    each_seed(async || {
        let sim = writing().await;
        let history = sim.history(&NOTES, &[OPERATOR, GUEST], &WRITER);
        let faults = sim.faults(&[OPERATOR, GUEST, CLOUD]);
        tokio::time::sleep(Duration::from_secs(60)).await;
        faults.end().await;
        sim.assert_history(history).await;
        sim.count(&[Reached::DatabaseStoppedMidAppend, Reached::AppendFailed]);
    });
}

#[test]
fn a_topic_read_page_by_page_misses_and_repeats_no_event_while_hosts_stop() {
    each_seed(async || {
        let sim = writing().await;
        let ledger = sim.ledger(&NOTES, &OPERATOR, &WRITER);
        let mut pages = pages(&sim.operator().database(), Start::All);
        let read: Arc<Mutex<Vec<Record>>> = Arc::default();
        let reading = Arc::clone(&read);
        let _reader = AbortOnDropHandle::new(tokio::spawn(async move {
            loop {
                let page = pages.next().await.expect("the read is repeated on its own");
                reading.lock().extend(page.events);
            }
        }));
        for stopped in [CLOUD, GUEST, CLOUD] {
            tokio::time::sleep(Duration::from_secs(5)).await;
            sim.host(&stopped).stop().await;
            tokio::time::sleep(Duration::from_secs(15)).await;
            sim.host(&stopped).start().await;
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
        let acknowledged = ledger.stop();
        assert!(
            !acknowledged.counts.is_empty(),
            "the database acknowledged appends"
        );
        let found = || acknowledged.found(&read.lock());
        let all = acknowledged.counts.len();
        sim.until(async || (found().len() == all).then_some(()))
            .await;
        assert_eq!(found(), acknowledged.counts);
        let read = read.lock().clone();
        assert!(
            read.windows(2).all(|two| two[0].position < two[1].position),
            "no event is repeated"
        );
    });
}

#[test]
fn a_database_whose_disk_is_lost_begins_again_and_its_readers_with_it() {
    each_seed(async || {
        let sim = Sim::new(paired()).await;
        let certificates = sim.operator().topic::<Certificate>();
        let set = certificates.set(&certificate("lost")).await;
        set.expect("appended");
        let mut followed = certificates.follow().await.expect("the operator reads");
        assert_eq!(followed.table().iter().count(), 1);
        sim.host(&CLOUD).lose().await;
        sim.deploy().await;
        while followed.table().iter().count() > 0 {
            followed.changed().await.expect("the operator reads");
        }
        let set = certificates.set(&certificate("new")).await;
        followed
            .reach(set.expect("appended"))
            .await
            .expect("the operator reads");
        assert_eq!(followed.table().iter().count(), 1);
        sim.settled().await;
    });
}

#[test]
fn a_read_sees_every_acknowledged_append() {
    each_seed(async || {
        let sim = writing().await;
        let (near, far) = (
            sim.operator(),
            sim.component(&placed(WRITER.as_str(), GUEST)),
        );
        for (value, (a, b)) in [(1, (&far, &near)), (2, (&near, &far))] {
            let appended = append(&a.database(), vec![note("a", Some(vec![value]))]).await;
            let reader = b.database();
            let page = reader.next(&NOTES, Some("a"), Start::Newest).await;
            let events = page.expect("the database answers").events.into_iter();
            let newest: Vec<_> = events.map(|event| (event.position, event.value)).collect();
            assert_eq!(newest, [(appended, Some(vec![value]))]);
        }
    });
}

#[test]
fn a_conflict_names_the_keys_newest_position() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let database = sim.operator().database();
        let put = || note("a", Some(vec![1]));
        let read = append(&database, vec![put()]).await;
        let newer = append(&database, vec![put()]).await;
        let stale = put().expected(Expected::Newest(read));
        let stale = database.append(&NOTES, vec![stale], None).await;
        let conflict = Conflict {
            index: 0,
            newest: Some(newer),
        };
        assert_eq!(stale, Ok(Err(conflict)));
        // A key with no value is expected absent.
        let created = note("b", Some(vec![1])).expected(Expected::Absent);
        append(&database, vec![created]).await;
    });
}

#[test]
fn a_batch_is_appended_whole_or_not_at_all() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let database = sim.operator().database();
        let b = || note("b", Some(vec![1]));
        append(&database, vec![b()]).await;
        let before = sim.records(&NOTES).await;
        let batch = vec![note("a", Some(vec![1])), b().expected(Expected::Absent)];
        let appended = database.append(&NOTES, batch, None).await;
        assert_matches!(appended, Ok(Err(Conflict { index: 1, .. })));
        assert_eq!(sim.records(&NOTES).await, before);
    });
}

/// Returns whether `error` is that `topic` is not one of `caller`'s.
fn foreign(error: &Error, caller: &Placement, topic: &TopicName) -> bool {
    let caller = Caller::Component(caller.clone());
    let refused = format!("`{topic}` is not a topic of {caller}");
    matches!(error, Error::Reject(reason) if reason.contains(&refused))
}

#[test]
fn an_app_reads_and_writes_its_own_topics_alone() {
    each_seed(async || {
        let apps = ["writer", "stranger"].map(|name| (name, CLOUD));
        let sim = Sim::builder(with_apps(locket(), &apps))
            .app("github:test/writer", "probe", &noting(FOREVER))
            .app("github:test/stranger", "probe", PLAIN)
            .start()
            .await;
        let written = sim.operator().database();
        let position = append(&written, vec![note("a", Some(vec![1]))]).await;
        for (name, topic, own) in [
            ("writer", NOTES, true),
            ("writer", OTHER, false),
            ("writer", Status::TOPIC, false),
            ("stranger", NOTES, false),
            ("stranger", Status::TOPIC, false),
        ] {
            let app = placed(name, CLOUD);
            let database = sim.component(&app).database();
            let puts = vec![note("a", Some(vec![1]))];
            let appended = database.append(&topic, puts, None).await.map(drop);
            let read = database.next(&topic, None, Start::Newest).await.map(drop);
            for answer in [appended, read] {
                match answer {
                    Ok(()) => assert!(own, "{name} reached `{topic}`"),
                    Err(error) => {
                        assert!(!own && foreign(&error, &app, &topic), "{name}: {error}");
                    }
                }
            }
            if !own {
                let file = database.file(&topic, position).await.map(drop);
                assert_matches!(file, Err(error) if foreign(&error, &app, &topic));
            }
        }
    });
}

#[test]
fn a_keys_newest_event_is_its_value_until_it_is_removed() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let database = sim.operator().database();
        let (one, two) = (note("a", Some(vec![1])), note("a", Some(vec![2])));
        append(&database, vec![one, two]).await;
        let newest = async || {
            let page = database.next(&NOTES, Some("a"), Start::Newest).await;
            let events = page.expect("the database answers").events.into_iter();
            events.map(|event| event.value).collect::<Vec<_>>()
        };
        assert_eq!(newest().await, [Some(vec![2])]);
        append(&database, vec![note("a", None)]).await;
        assert_eq!(newest().await, []);
        let values = notes(&sim).await.into_iter().map(|(_, value)| value);
        let values: Vec<_> = values.collect();
        assert_eq!(values, [Some(vec![1]), Some(vec![2]), None]);
    });
}

#[test]
fn positions_rise_across_topics() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let database = sim.operator().database();
        let append = async |topic: &TopicName| {
            let put = note("a", Some(vec![1]));
            let appended = database.append(topic, vec![put], None).await;
            appended.expect("appended").expect("no conflict")
        };
        let first = append(&NOTES).await;
        let other = append(&OTHER).await;
        let second = append(&NOTES).await;
        assert!(first < other && other < second);
        let positions = async |topic: &TopicName| {
            let records = sim.records(topic).await.into_iter();
            records.map(|record| record.position).collect::<Vec<_>>()
        };
        assert_eq!(positions(&NOTES).await, [first, second]);
        assert_eq!(positions(&OTHER).await, [other]);
    });
}

#[test]
fn an_event_says_who_wrote_it_when_and_what_caused_it() {
    each_seed(async || {
        let sim = writing().await;
        let writer = placed(WRITER.as_str(), GUEST);
        let database = sim.component(&writer).database();
        let clock = sim.host(&CLOUD);
        let before = clock.now().as_millis();
        let cause = append(&database, vec![note("a", Some(vec![1]))]).await;
        let after = clock.now().as_millis();
        tokio::time::sleep(Duration::from_secs(60)).await;
        let keyless = Put {
            key: None,
            ..note("a", Some(vec![2]))
        };
        let appended = database.append(&NOTES, vec![keyless], Some(cause)).await;
        assert_matches!(appended, Ok(Ok(_)));
        let records = sim.records(&NOTES).await;
        let writer = Caller::Component(writer);
        let said = |record: &Record| (record.key.clone(), record.by.clone(), record.cause);
        let said: Vec<_> = records.iter().map(said).collect();
        let expected = [
            (Some("a".to_owned()), writer.clone(), None),
            (None, writer, Some(cause)),
        ];
        assert_eq!(said, expected);
        let (first, second) = (records[0].time, records[1].time);
        assert!((before..=after).contains(&u128::from(first)), "{first}");
        assert!(
            (60_000..61_000).contains(&(second - first)),
            "{first} then {second}"
        );
    });
}

#[test]
fn a_read_after_the_last_event_waits_for_one_for_at_most_a_minute() {
    each_seed(async || {
        let sim = writing().await;
        let reader = placed(WRITER.as_str(), GUEST);
        let mut pages = pages(&sim.component(&reader).database(), Start::All);
        let empty = pages.next().await.expect("the database answers");
        assert!(empty.events.is_empty() && empty.last);
        let started = Instant::now();
        let waited = pages.next().await.expect("the database answers");
        assert!(waited.events.is_empty() && waited.last);
        let waited = started.elapsed();
        assert!((WAITS..WAITS + BEGUN).contains(&waited), "{waited:?}");
        let database = sim.operator().database();
        let (page, appended) = tokio::join!(pages.next(), async {
            tokio::time::sleep(WAITS / 2).await;
            let puts = vec![note("a", Some(vec![1])), note("b", Some(vec![2]))];
            append(&database, puts).await
        });
        let events = page.expect("the database answers").events.into_iter();
        let positions: Vec<Position> = events.map(|event| event.position).collect();
        assert_eq!(positions, [appended, appended.next()]);
        let waited = started.elapsed();
        assert!(waited < 2 * WAITS, "the event is read as it is appended");
    });
}

#[test]
fn a_topic_of_many_pages_is_read_in_order() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let database = sim.operator().database();
        let mut appended = Vec::new();
        for _ in 0..4 {
            let batch = (0..200).map(|_| note("a", Some(vec![1]))).collect();
            let first = u64::from(append(&database, batch).await);
            appended.extend((first..first + 200).map(Position::from));
        }
        let records = sim.records(&NOTES).await.into_iter();
        let read: Vec<Position> = records.map(|record| record.position).collect();
        assert_eq!(read, appended);
    });
}

#[test]
fn a_fold_resumed_after_any_position_equals_the_fold_from_the_start() {
    each_seed(async || {
        for keep in [
            "retention = \"forever\"",
            "retention = \"60s\"",
            "compact = true",
        ] {
            let sim = Sim::builder(with_apps(locket(), &[("reader", GUEST)]))
                .app("github:test/reader", "probe", &noting(keep))
                .start()
                .await;
            let database = sim.operator().database();
            let reading = sim.component(&placed("reader", GUEST)).database();
            let mut resumed = pages(&reading, Start::Newest);
            let (mut folded, mut newest) = (Table::<u8>::default(), None);
            for count in 0..=APPENDS {
                if count == sim.seed() % APPENDS {
                    if let Some(newest) = newest {
                        reach(&mut resumed, &mut folded, newest).await;
                    }
                    sim.partition(&GUEST, &CLOUD);
                }
                let key = ["a", "b", "c"][usize::try_from(count % 3).expect("small")];
                let value = (count % 4 != 3).then(|| vec![u8::try_from(count).expect("small")]);
                newest = Some(append(&database, vec![note(key, value)]).await);
                tokio::time::sleep(BETWEEN).await;
            }
            sim.heal(&GUEST, &CLOUD);
            let newest = newest.expect("appended");
            reach(&mut resumed, &mut folded, newest).await;
            let mut whole = Table::<u8>::default();
            reach(&mut pages(&database, Start::Newest), &mut whole, newest).await;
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
fn a_waiting_read_is_refused_once_its_topic_is_withdrawn() {
    each_seed(async || {
        let sim = Sim::builder(with_apps(locket(), &[("reader", CLOUD)]))
            .app("github:test/reader", "probe", &noting(FOREVER))
            .app("github:test/unread", "probe", PLAIN)
            .start()
            .await;
        let reader = placed("reader", CLOUD);
        let mut pages = pages(&sim.component(&reader).database(), Start::All);
        assert_matches!(pages.next().await, Ok(page) if page.last);
        sim.lock("reader", "github:test/unread");
        let refused = async {
            loop {
                if let Err(error) = pages.next().await {
                    return error;
                }
            }
        };
        let (_, refused) = tokio::join!(sim.deploy(), refused);
        assert!(foreign(&refused, &reader, &NOTES), "{refused}");
    });
}

#[test]
fn a_period_topic_drops_events_older_than_its_period_and_removes_their_keys() {
    each_seed(async || {
        let produces = noting("retention = \"300s\"");
        let sim = Sim::builder(with_apps(locket(), &[("notes", CLOUD)]))
            .app("github:test/notes", "probe", &produces)
            .start()
            .await;
        let database = sim.operator().database();
        append(&database, vec![note("old", Some(vec![1]))]).await;
        tokio::time::sleep(Duration::from_secs(200)).await;
        append(&database, vec![note("new", Some(vec![1]))]).await;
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
                envelope
                    .verify(&locket.id(), None)
                    .expect("the locket signed it");
                envelope.serial
            })
            .collect();
        assert_eq!(serials, [1, 2, 3, 4]);
    });
}

#[test]
fn the_database_answers_once_the_first_declaration_exists() {
    each_seed(async || {
        let sim = Sim::builder(paired()).undeclared().start().await;
        let status = sim.component(&kernel(GUEST)).topic::<Status>();
        let unanswered = tokio::time::timeout(BEGUN, status.get(&GUEST)).await;
        assert!(unanswered.is_err(), "no database answers within {BEGUN:?}");
        sim.deploy().await;
        assert_matches!(status.get(&GUEST).await, Ok(Some(_)));
    });
}

#[test]
fn a_stranger_is_not_answered() {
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
        assert_matches!(member, Ok(Ok(Some(_))), "a host is answered");
        assert_matches!(stranger, Err(_) | Ok(Err(_)), "a stranger reads nothing");
    });
}

/// Appends `put`, which has no file, to `topic` as the component `by`.
async fn write(sim: &Sim, by: &Placement, topic: &TopicName, put: &Put<()>) -> schema::Result<()> {
    let put = put.clone().map_file(|()| futures::stream::empty().boxed());
    let database = sim.component(by).database();
    let appended = database.append(topic, vec![put], None).await?;
    appended.expect("a put without a condition has no conflict");
    Ok(())
}

/// Returns whether `written` is refused because `topic`, which is `by`'s, does not take the event
/// from it.
fn untaken(written: &schema::Result<()>, by: &Placement, topic: &TopicName) -> bool {
    let by = Caller::Component(by.clone());
    let refused = format!("`{topic}` does not take this event from {by}");
    matches!(written, Err(Error::Reject(reason)) if reason.contains(&refused))
}

/// Returns the event of a thing that a maker on `host` made.
fn made(host: Name) -> Thing {
    Thing {
        key: Key {
            host,
            maker: Name::from_static("nixos"),
            thing: None,
        },
        serial: 1,
        found: None,
        outputs: BTreeMap::new(),
        whose: Whose::Ours,
        stage: Stage::Settled,
    }
}

#[test]
fn a_hosts_component_writes_its_own_hosts_status_alone() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let guest = kernel(GUEST);
        let declaration = sim.declaration();
        let status = |host: &Name| Put::set(&schema::test::status(&declaration, host));
        let refused = write(&sim, &guest, &Status::TOPIC, &status(&CLOUD)).await;
        assert!(untaken(&refused, &guest, &Status::TOPIC), "{refused:?}");
        let written = write(&sim, &guest, &Status::TOPIC, &status(&GUEST)).await;
        assert_eq!(written, Ok(()));
    });
}

#[test]
fn a_hosts_component_writes_its_own_hosts_things_alone() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let guest = placed("nixos", GUEST);
        let refused = write(&sim, &guest, &Thing::TOPIC, &Put::set(&made(CLOUD))).await;
        assert!(untaken(&refused, &guest, &Thing::TOPIC), "{refused:?}");
        let written = write(&sim, &guest, &Thing::TOPIC, &Put::set(&made(GUEST))).await;
        assert_eq!(written, Ok(()));
    });
}

#[test]
fn a_component_at_the_operators_site_writes_no_hosts_key() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let kernel = Placement {
            component: Name::from_static("edge"),
            site: Site::Operator,
        };
        let status = Put::set(&schema::test::status(&sim.declaration(), &CLOUD));
        let refused = write(&sim, &kernel, &Status::TOPIC, &status).await;
        assert_matches!(refused, Err(Error::Reject(_)));
    });
}

/// Starts [`locket`] with the app `probe` on `host`, which declares [`NOTES`], and the app
/// `stranger` beside it, which declares no topic. Returns the simulation and the probe.
async fn probed(host: Name) -> (Sim, Placement) {
    let sim = Sim::builder(with_apps(locket(), &[("stranger", host.clone())]))
        .probe(&host, &noting(FOREVER))
        .app("github:test/stranger", "probe", PLAIN)
        .start()
        .await;
    (sim, placed("probe", host))
}

/// Returns the probe's request to append the note `key` with a file of `bytes`.
fn attach(key: &str, bytes: &[u8]) -> Append {
    Append {
        topic: NOTES.to_string(),
        key: key.to_owned(),
        value: vec![1],
        file: Some(guest::Contents {
            bytes: bytes.to_vec(),
            finished: true,
        }),
    }
}

/// Appends the note `key` with a file of `bytes` as the probe `probe`, and returns its position.
async fn attached(sim: &Sim, probe: &Placement, key: &str, bytes: &[u8]) -> u64 {
    let appended = sim.operator().call(probe, attach(key, bytes)).await;
    appended.expect("the probe answers").expect("appended")
}

/// Returns the file of the note at `position` as `probe` reads it.
async fn read(sim: &Sim, probe: &Placement, position: u64) -> schema::Result<Vec<u8>> {
    let read = ReadFile {
        topic: NOTES.to_string(),
        position,
    };
    let read = sim.operator().call(probe, read).await;
    read.expect("the probe answers")
}

/// Returns whether `host` keeps the file of `bytes`.
fn keeps(sim: &Sim, host: &Name, bytes: &[u8]) -> bool {
    let files = sim.host(host).state("database/files");
    files.contains_key(std::path::Path::new(&Hash::of(bytes).to_string()))
}

#[test]
fn an_event_says_the_hash_and_size_of_its_file_which_its_position_reads() {
    each_seed(async || {
        let (sim, probe) = probed(CLOUD).await;
        let position = attached(&sim, &probe, "a", OLD).await;
        let file = File {
            hash: Hash::of(OLD),
            size: u64::try_from(OLD.len()).expect("small"),
        };
        let records = sim.records(&NOTES).await.into_iter();
        let files: Vec<_> = records.map(|event| (event.position, event.file)).collect();
        assert_eq!(files, [(position.into(), Some(file))]);
        assert_eq!(read(&sim, &probe, position).await, Ok(OLD.to_vec()));
    });
}

#[test]
fn a_file_is_verified_against_its_hash_as_it_is_read() {
    each_seed(async || {
        let (sim, probe) = probed(CLOUD).await;
        let position = attached(&sim, &probe, "a", OLD).await;
        let files = sim.host(&CLOUD).directories().state.join("database/files");
        let path = files.join(Hash::of(OLD).to_string());
        std::fs::write(path, NEW).expect("the disk is written");
        let read = read(&sim, &probe, position).await;
        assert_matches!(read, Err(Error::Reject(reason)) if reason.contains("damaged"));
    });
}

#[test]
fn an_unfinished_file_appends_nothing() {
    each_seed(async || {
        let (sim, probe) = probed(CLOUD).await;
        let unfinished = Append {
            file: Some(guest::Contents {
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
fn a_file_appends_however_long_its_transfer_takes_while_its_bytes_keep_flowing() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let chunks = futures::stream::iter(0..9_u8).then(async |chunk| {
            tokio::time::sleep(Duration::from_secs(10)).await;
            Ok(Bytes::from(vec![chunk]))
        });
        let put = note("a", Some(vec![1])).file(chunks.boxed());
        append(&sim.operator().database(), vec![put]).await;
    });
}

#[test]
fn a_file_is_read_only_through_an_event_its_reader_may_read() {
    each_seed(async || {
        let (sim, probe) = probed(CLOUD).await;
        let position = attached(&sim, &probe, "a", OLD).await;
        let stranger = placed("stranger", CLOUD);
        assert_matches!(read(&sim, &stranger, position).await, Err(_));
        let operator = sim.operator().database();
        let fileless = append(&operator, vec![note("b", Some(vec![1]))]).await;
        let fileless = read(&sim, &probe, fileless.into()).await;
        assert_matches!(fileless, Err(Error::Reject(_)));
        let other = operator.file(&OTHER, position.into()).await;
        assert!(other.is_err(), "the event is of another topic");
        let read = operator.file(&NOTES, position.into()).await;
        let read = read.expect("the operator reads every topic");
        let bytes: Vec<Bytes> = read.map(|chunk| chunk.expect("whole")).collect().await;
        assert_eq!(bytes.concat(), OLD);
    });
}

#[test]
fn a_file_is_kept_once_on_the_databases_host_alone() {
    each_seed(async || {
        let (sim, probe) = probed(GUEST).await;
        let count = || sim.host(&CLOUD).state("database/files").len();
        let before = count();
        let mut last = 0;
        for key in ["a", "b"] {
            last = attached(&sim, &probe, key, OLD).await;
        }
        assert_eq!(count(), before + 1);
        let kept = [CLOUD, GUEST].map(|host| keeps(&sim, &host, OLD));
        assert_eq!(kept, [true, false]);
        assert_eq!(read(&sim, &probe, last).await, Ok(OLD.to_vec()));
    });
}
