//! What a caller of the database can count on while its storage fails, its log closes, and other
//! processes open it.

use std::assert_matches;
use std::collections::BTreeSet;
use std::fs;
use std::sync::atomic::Ordering::SeqCst;
use std::time::Duration;

use identity::{Credential, EndpointId, Names};
use kernel::{Directories, Kernel, Native as _};
use schema::database::{Conflict, Expected};
use schema::declaration::{Declaration, Envelope, Storage};
use schema::kernel::{Ended, State};
use schema::outage::Outage;
use schema::test::{LOCKET, VM, root};
use schema::{Event as _, Name, Retention, native};
use tokio::time::{Instant, sleep, timeout};

use super::*;
use crate::Database;

/// What a caller is told while the storage is away.
const AWAY: &str = "`file:///srv/locket`: the storage failed: Generic faulty error: no network";

/// How long a command waits for the database before it says that it does.
const SILENT: Duration = Duration::from_secs(10);

/// A kernel with the database, which reaches the storage of a [`Place`].
struct Process {
    kernel: Kernel,
    /// The directories of its host.
    _directory: TempDir,
}

/// Returns the locket's declaration `serial`, with the database on `host` and its data at `place`.
fn declaration(place: &Place, serial: u64, host: Name) -> Declaration {
    let mut declaration = Declaration {
        serial,
        database: host.clone(),
        storage: Storage {
            address: place.storage.address().to_owned(),
            audience: None,
        },
        ..Declaration::default()
    };
    let database = declaration.components.get_mut(&native::DATABASE);
    database.expect("a component").hosts = vec![host];
    declaration
}

impl Process {
    /// Starts the kernel of `host`, which applies `declaration` and has the storage of `place` alone.
    async fn start(place: &Place, host: Name, declaration: &Declaration) -> Process {
        Process::among(std::slice::from_ref(place), host, declaration).await
    }

    /// Starts the kernel of `host`, which applies `declaration` and has the storages of `places`.
    async fn among(places: &[Place], host: Name, declaration: &Declaration) -> Process {
        drop(tracing_subscriber::fmt().with_test_writer().try_init());
        let directory = tempfile::tempdir().expect("a directory");
        let names = Names {
            locket: LOCKET,
            host,
        };
        let credential = Credential::new(&root(0), names, None);
        let id = EndpointId::from(credential.seed().id());
        let endpoint = net::Network::new(0).endpoint(id, BTreeSet::new());
        let directories = Directories {
            root: directory.path().join("root"),
            state: directory.path().join("state"),
        };
        let storages: Vec<_> = places.iter().map(|place| place.storage.clone()).collect();
        let reach = move |declaration: &Declaration| {
            let address = declaration.storage.address.as_str();
            let mut storages = storages.iter();
            let storage = storages.find(|storage| storage.address() == address);
            Ok(storage.expect("a storage of the test").clone())
        };
        let new = move |kernel| Database::reaching(kernel, reach);
        let kernel = Kernel::host(credential, endpoint, directories).native(native::DATABASE, new);
        let kernel = kernel.start().await.expect("the kernel starts");
        let process = Process {
            kernel,
            _directory: directory,
        };
        process.declare(declaration);
        process
    }

    fn declare(&self, declaration: &Declaration) {
        let declared = Envelope::seal(declaration, &root(0).child(&LOCKET));
        self.kernel
            .declare(declared)
            .expect("the declaration applies");
    }

    fn database(&self) -> &Database {
        let database = self.kernel.native::<Database>(&native::DATABASE);
        database.expect("registered")
    }

    async fn reaches(&self, reached: impl Fn(&State) -> bool) -> State {
        let mut state = self.database().state();
        let reached = state.wait_for(|state| reached(state));
        let reached = timeout(Duration::from_secs(3600), reached).await;
        let state = reached.expect("within an hour").expect("the kernel runs");
        state.clone()
    }

    async fn runs(&self) {
        self.reaches(|state| *state == State::Running).await;
    }

    /// Waits until the database says that another has the log, by what `whose` says.
    async fn gives_way(&self, whose: &str) {
        let gives_way = |state: &State| matches!(state, State::Restarting(Ended::State(why)) if why.contains(whose));
        self.reaches(gives_way).await;
    }

    /// Appends `puts` to [`NOTES`].
    async fn append(&self, puts: Vec<Put>) -> Result<Appended, Error> {
        let puts = puts.into_iter().map(|put| Put {
            key: put.key,
            value: put.value,
            file: None,
            expected: put.expected,
        });
        let shared = Arc::clone(&self.database().shared);
        shared.append(user(), &NOTES, puts.collect(), None).await
    }

    /// Appends `puts` again for as long as the database says that it has stopped, as a caller does.
    async fn insist(&self, puts: Vec<Put>) -> Appended {
        loop {
            match self.append(puts.clone()).await {
                Ok(appended) => return appended,
                Err(Error::Stopped(_)) => sleep(Duration::from_millis(100)).await,
                Err(error) => panic!("{error:?}"),
            }
        }
    }

    /// Returns each value of [`NOTES`].
    async fn values(&self) -> Vec<Vec<u8>> {
        values(&self.database().shared.open().expect("open").store).await
    }
}

fn numbers(count: u8) -> Vec<Vec<u8>> {
    (0..count).map(|value| vec![value]).collect()
}

fn local() -> [Place; 2] {
    [Place::memory(InMemory::new()), Place::folder()]
}

#[tokio::test(start_paused = true)]
async fn an_append_whose_answers_are_lost_succeeds_and_is_stored_once() {
    for place in local() {
        let process = Process::start(&place, CLOUD, &declaration(&place, 1, CLOUD)).await;
        process.runs().await;
        place.faults.lost.store(11, SeqCst);
        for value in 0..24 {
            let appended = process.append(vec![note("a", [value])]).await;
            assert_matches!(appended, Ok(Ok(_)), "{value} on {}", place.storage);
        }
        assert_eq!(process.values().await, numbers(24), "{}", place.storage);
    }
}

#[tokio::test(start_paused = true)]
async fn of_two_callers_with_one_condition_one_appends_and_an_append_again_names_its_event() {
    for place in local() {
        let process = Process::start(&place, CLOUD, &declaration(&place, 1, CLOUD)).await;
        process.runs().await;
        place.faults.lost.store(5, SeqCst);
        let mut expected = Expected::Absent;
        for value in 0..6 {
            let put = |value| Put {
                expected: Some(expected),
                ..note("a", [value])
            };
            let (one, other) = tokio::join!(
                process.insist(vec![put(value)]),
                process.insist(vec![put(value + 100)]),
            );
            let (first, conflict, stored) = match (one, other) {
                (Ok(first), Err(conflict)) => (first, conflict, value),
                (Err(conflict), Ok(first)) => (first, conflict, value + 100),
                both => panic!("{both:?}"),
            };
            let newest = Conflict {
                index: 0,
                newest: Some(first),
            };
            assert_eq!(conflict, newest);
            // The caller whose answer was lost on the way to it.
            assert_eq!(process.insist(vec![put(stored)]).await, Err(newest));
            assert_eq!(process.values().await.len(), usize::from(value) + 1);
            expected = Expected::Newest(first);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn an_append_waits_for_a_storage_that_is_away_and_a_log_opens_once_it_is_back() {
    let place = Place::memory(InMemory::new());
    let process = Process::start(&place, CLOUD, &declaration(&place, 1, CLOUD)).await;
    process.runs().await;
    assert_matches!(process.append(vec![note("a", [0])]).await, Ok(Ok(_)));

    place.faults.down.store(true, SeqCst);
    let began = Instant::now();
    let returns = async {
        sleep(Duration::from_secs(600)).await;
        place.faults.down.store(false, SeqCst);
    };
    // One append waits; whoever comes after it, or reads, is told why it has to.
    let others = async {
        sleep(Duration::from_secs(1)).await;
        let shared = &process.database().shared;
        let read = async { shared.next(&NOTES, None, Start::All).await };
        let (appended, read) = tokio::join!(process.append(vec![note("a", [9])]), read);
        assert!(began.elapsed() < SILENT);
        assert_matches!(appended, Err(Error::Stopped(why)) if why == AWAY);
        assert_matches!(read, Err(Error::Stopped(why)) if why == AWAY);
        assert_matches!(
            process.append(vec![note("a", [9])]).await,
            Err(Error::Stopped(_))
        );
    };
    let append = process.append(vec![note("a", [1])]);
    let (appended, (), ()) = tokio::join!(append, returns, others);
    assert_matches!(appended, Ok(Ok(_)));
    assert!(began.elapsed() < Duration::from_secs(620));
    assert_eq!(process.values().await, numbers(2));
    sleep(Duration::from_secs(1)).await;
    let topic = Outage::TOPIC;
    let outages = process
        .database()
        .shared
        .next(&topic, None, Start::All)
        .await;
    let outages = outages.expect("a page").events;
    assert_eq!(outages.len(), 1);
    let outage = outages[0].value.as_ref().expect("a value");
    let outage: Outage = schema::decode(outage).expect("an outage");
    assert_eq!(outage.why, AWAY);
    drop(process);

    place.faults.down.store(true, SeqCst);
    let process = Process::start(&place, CLOUD, &declaration(&place, 1, CLOUD)).await;
    let state = process.reaches(|state| *state != State::Loading).await;
    let State::Restarting(Ended::State(report)) = &state else {
        panic!("{state:?}");
    };
    assert_eq!(report, AWAY);
    assert_matches!(
        process.append(vec![note("a", [2])]).await,
        Err(Error::Stopped(_))
    );
    sleep(Duration::from_secs(600)).await;
    place.faults.down.store(false, SeqCst);
    let began = Instant::now();
    process.runs().await;
    assert!(began.elapsed() <= Duration::from_secs(60));
    assert_matches!(process.append(vec![note("a", [2])]).await, Ok(Ok(_)));
    assert_eq!(process.values().await, numbers(3));
}

#[tokio::test(start_paused = true)]
async fn of_two_processes_of_one_host_the_first_gives_way_for_good() {
    let place = Place::memory(InMemory::new());
    let first = Process::start(&place, CLOUD, &declaration(&place, 1, CLOUD)).await;
    first.runs().await;
    assert_matches!(first.append(vec![note("a", [0])]).await, Ok(Ok(_)));
    let second = Process::start(&place, CLOUD, &declaration(&place, 1, CLOUD)).await;
    second.runs().await;
    first.gives_way("on `cloud` by declaration 1").await;
    for value in 1..10 {
        sleep(Duration::from_secs(600)).await;
        assert_matches!(
            first.append(vec![note("a", [9])]).await,
            Err(Error::Stopped(_))
        );
        assert_matches!(second.append(vec![note("a", [value])]).await, Ok(Ok(_)));
    }
    assert_eq!(second.values().await, numbers(10));
    // A new declaration is for whoever has the log next.
    drop(second);
    first.declare(&declaration(&place, 2, CLOUD));
    first.runs().await;
    assert_eq!(first.values().await, numbers(10));
}

#[tokio::test(start_paused = true)]
async fn the_host_of_an_older_declaration_gives_way_to_that_of_a_newer_one() {
    let place = Place::memory(InMemory::new());
    let old = Process::start(&place, CLOUD, &declaration(&place, 1, CLOUD)).await;
    old.runs().await;
    assert_matches!(old.append(vec![note("a", [0])]).await, Ok(Ok(_)));
    let new = Process::start(&place, VM, &declaration(&place, 2, VM)).await;
    new.runs().await;
    old.gives_way("on `vm` by declaration 2").await;
    drop(old);
    // Restarted, it still has the older one.
    let old = Process::start(&place, CLOUD, &declaration(&place, 1, CLOUD)).await;
    old.gives_way("on `vm` by declaration 2").await;
    assert_matches!(new.append(vec![note("a", [1])]).await, Ok(Ok(_)));
    old.declare(&declaration(&place, 3, CLOUD));
    old.runs().await;
    assert_eq!(old.values().await, numbers(2));
}

#[tokio::test(start_paused = true)]
async fn a_late_write_of_an_older_declarations_host_stops_no_newer_one() {
    let place = Place::memory(InMemory::new());
    let new = Process::start(&place, VM, &declaration(&place, 2, VM)).await;
    new.runs().await;
    assert_matches!(new.append(vec![note("a", [0])]).await, Ok(Ok(_)));
    // The other read the head before the newer one wrote its own, and is asleep since.
    let late = Head {
        owner: Owner {
            locket: locket(0),
            declaration: (1, Hash::of(b"")),
            host: CLOUD,
            process: 1,
        },
        log: 0,
    };
    late.write(&place.storage).await.expect("written");
    let opened = Store::open(&place.storage, 0).await.expect("opened");
    opened.begin(1000).await.expect("it goes on");
    assert_matches!(new.insist(vec![note("a", [1])]).await, Ok(_));
    assert_eq!(new.values().await, numbers(2));
}

/// Two storages of different addresses.
fn two() -> [Place; 2] {
    ["gs://one", "gs://other"].map(|address| {
        let (storage, faults) = Faulty::bucket(address, InMemory::new());
        Place::new(storage, faults, None)
    })
}

#[tokio::test(start_paused = true)]
async fn a_log_goes_to_another_storage_with_each_event_and_file() {
    let places = two();
    let [one, other] = &places;
    for place in &places {
        place.faults.slow.store(5, SeqCst);
    }
    let process = Process::among(&places, CLOUD, &declaration(one, 1, CLOUD)).await;
    process.runs().await;
    let shared = Arc::clone(&process.database().shared);
    let (done, mut stop) = tokio::sync::oneshot::channel::<()>();
    let writers = (0..16_u8).map(|writer| {
        let (shared, stop) = (Arc::clone(&shared), &done);
        async move {
            let mut acknowledged = Vec::new();
            for number in 0_u32.. {
                if stop.is_closed() {
                    break;
                }
                let value = [&[writer], &number.to_be_bytes()[..]].concat();
                let put = Put {
                    key: Some("a".to_owned()),
                    value: Some(value.clone()),
                    file: Some(contents(value.clone())),
                    expected: None,
                };
                let shared = Arc::clone(&shared);
                match shared.append(user(), &NOTES, vec![put], None).await {
                    Ok(Ok(position)) => acknowledged.push((position, value)),
                    Ok(Err(conflict)) => panic!("{conflict:?}"),
                    Err(_) => {}
                }
                sleep(Duration::from_millis(1)).await;
            }
            acknowledged
        }
    });
    let moves = async {
        // To the other, back, and to the other again.
        for (serial, place) in [(2, other), (3, one), (4, other)] {
            sleep(Duration::from_secs(1)).await;
            process.declare(&declaration(place, serial, CLOUD));
            let is_there = async {
                let is_there = |open: &Option<Arc<Open>>| {
                    let open = open.as_ref();
                    open.is_some_and(|open| open.storage.address() == place.storage.address())
                };
                let mut open = shared.open.subscribe();
                drop(open.wait_for(is_there).await.expect("the database runs"));
            };
            timeout(Duration::from_secs(60), is_there)
                .await
                .expect("within a minute");
        }
        stop.close();
    };
    let (acknowledged, ()) = futures::join!(futures::future::join_all(writers), moves);
    let open = shared.open().expect("open");
    let held: Vec<_> = records(&open.store).await;
    let mut count = 0;
    for (position, value) in acknowledged.into_iter().flatten() {
        count += 1;
        let record = held.iter().find(|record| record.position == position);
        assert_eq!(
            record.and_then(|record| record.value.clone()),
            Some(value.clone())
        );
        let file = shared.file(&NOTES, position, 0).await.expect("a file");
        assert_eq!(collected(file).await.expect("whole"), value);
    }
    assert!(count > 100, "{count}");
}

#[tokio::test(start_paused = true)]
async fn a_log_stays_where_it_is_until_the_other_storage_answers() {
    let places = two();
    let [one, other] = &places;
    let process = Process::among(&places, CLOUD, &declaration(one, 1, CLOUD)).await;
    process.runs().await;
    other.faults.down.store(true, SeqCst);
    process.declare(&declaration(other, 2, CLOUD));
    for value in 0..5 {
        sleep(Duration::from_secs(60)).await;
        assert_matches!(process.append(vec![note("a", [value])]).await, Ok(Ok(_)));
    }
    let address = || {
        process
            .database()
            .shared
            .open()
            .expect("open")
            .storage
            .address()
            .to_owned()
    };
    assert_eq!(address(), "gs://one");
    other.faults.down.store(false, SeqCst);
    sleep(Duration::from_secs(90)).await;
    assert_eq!(address(), "gs://other");
    assert_eq!(process.values().await, numbers(5));

    // The one that has it is gone for good: a person goes on from the host's copy.
    assert_matches!(process.append(vec![note("a", [5])]).await, Ok(Ok(_)));
    other.faults.down.store(true, SeqCst);
    process.declare(&declaration(one, 3, CLOUD));
    process.gives_way("the log stays in `gs://other`").await;
    let directory = process.database().shared.kernel.directory().to_owned();
    fs::rename(directory.join("copy"), directory.join("restore")).expect("renamed");
    process.runs().await;
    assert_eq!(address(), "gs://one");
    let values = process.values().await;
    assert!(
        numbers(6).starts_with(&values) && values.len() >= 5,
        "{values:?}"
    );
}

/// The requests that an idle database makes of its storage in an hour, at most.
const REQUESTS: u64 = 250;

#[tokio::test(start_paused = true)]
async fn an_idle_database_asks_little_of_its_storage_and_a_read_that_waits_nothing() {
    const HOURS: u32 = 48;
    let place = Place::memory(InMemory::new());
    let declared = declaration(&place, 1, CLOUD);
    let process = Process::start(&place, CLOUD, &declared).await;
    process.runs().await;
    for value in 0..20 {
        assert_matches!(process.append(vec![note("a", [value])]).await, Ok(Ok(_)));
    }
    drop(process);
    // The next one reads the events from the storage's tables.
    let process = Process::start(&place, CLOUD, &declared).await;
    process.runs().await;
    let shared = &process.database().shared;
    let reads = ["a", "b", "c"].map(|key| async move {
        let mut after = Start::All;
        loop {
            let page = shared.next(&NOTES, Some(key), after).await.expect("a page");
            after = Start::After(page.next);
        }
    });
    let hours = async {
        sleep(Duration::from_secs(3600)).await;
        place.faults.asked.lock().clear();
        sleep(Duration::from_secs(3600) * HOURS).await;
        place.faults.asked.lock().clone()
    };
    let asked = tokio::select! {
        never = futures::future::join_all(reads) => panic!("{never:?}"),
        asked = hours => asked,
    };
    println!("in {HOURS} hours: {asked:?}");
    for events in ["get wal", "get compacted"] {
        assert_eq!(asked.get(events), None, "{asked:?}");
    }
    let every: u64 = asked.values().sum();
    assert!(every <= REQUESTS * u64::from(HOURS), "{asked:?}");
}

#[tokio::test(start_paused = true)]
async fn an_end_at_any_request_leaves_each_acknowledged_append_and_each_whole() {
    let place = Place::memory(InMemory::new());
    *place.faults.moments.lock() = Some(Vec::new());
    // Each append is of as many events as its number, or of large ones, and of a file.
    let puts = |number: u8| {
        let value = match number % 5 {
            4 => vec![number; 600 << 10],
            _ => vec![number],
        };
        vec![note("a", value); usize::from(number) + 1]
    };
    let mut time = 1000;
    for opening in 0..3 {
        let open = place.open(time).await;
        time += 1000;
        for number in opening * 5..opening * 5 + 5 {
            let staged = open
                .files
                .stage(contents(vec![number; 10]))
                .await
                .expect("staged");
            let mut puts = puts(number);
            puts[0].file = Some(open.files.keep(staged).await.expect("kept"));
            assert_matches!(append(&open.store, &puts).await, Ok(Ok(_)));
            *place.faults.acknowledged.lock() += 1;
        }
        let topics = [(NOTES, Retention::Forever)].into();
        open.store
            .retain(&user(), time, &topics)
            .await
            .expect("retained");
        if opening > 0 {
            open.store.close().await;
        }
    }
    let moments = place.faults.moments.lock().take().expect("recorded");
    assert!(moments.len() > 60, "{}", moments.len());
    for moment in moments {
        let left = Place::memory(moment.objects);
        let open = left.open(9000).await;
        let held = records(&open.store).await;
        let mut rest = held.iter();
        let mut whole = 0;
        while let Some(first) = rest.next() {
            let puts = puts(u8::try_from(whole).expect("a few"));
            assert_eq!(first.value, puts[0].value);
            let file = open.files.read(first.file.expect("a file"), 0).await;
            let file = collected(file.expect("read").expect("there")).await;
            assert_eq!(
                file.expect("whole"),
                vec![u8::try_from(whole).expect("a few"); 10]
            );
            for put in &puts[1..] {
                assert_eq!(rest.next().map(|event| &event.value), Some(&put.value));
            }
            whole += 1;
        }
        assert!(
            whole >= moment.acknowledged,
            "{whole} of {}",
            moment.acknowledged
        );
    }
}
