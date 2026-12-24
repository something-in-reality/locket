//! What a caller of the database can count on while its storage fails, its log closes, and other
//! processes open it.

use std::assert_matches;
use std::collections::BTreeSet;
use std::sync::OnceLock;
use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, SystemTime};

use identity::{Credential, EndpointId, Names};
use kernel::{Directories, Kernel, Message};
use net::local::Incoming;
use schema::database::Append;
use schema::declaration::{Declaration, Envelope, Signed, Storage};
use schema::kernel::{Declare, State};
use schema::test::{LOCKET, root};
use schema::wire::Call;
use schema::{Name, Request as _, Retention, Transient as _, UserName, native};
use tokio::time::{Instant, sleep, timeout};

use super::*;
use crate::{Database, Shared};

/// Returns the user of the database's host.
fn owner() -> UserName {
    "user".parse().expect("a user's name")
}

/// A kernel with the database, which reaches the storage of a [`Place`].
struct Process {
    kernel: Kernel,
    shared: Arc<Shared>,
    /// The directories of its host.
    _directory: TempDir,
}

/// Returns the locket's declaration `serial`, with the database on `host` and its data at `place`.
fn declaration(place: &Place, serial: u64, host: Name) -> Declaration {
    let mut declaration = Declaration {
        serial,
        database: host.clone(),
        storage: Storage {
            address: place.storage.to_string(),
            audience: None,
        },
        ..Declaration::default()
    };
    let users = &mut declaration.hosts.get_mut(&host).expect("a host").users;
    users.insert(owner());
    let database = declaration.components.get_mut(&native::DATABASE);
    database.expect("a component").hosts = vec![host];
    declaration
}

/// Returns `declaration`, signed with the locket's key.
fn sealed(declaration: &Declaration) -> Signed {
    Envelope::seal(declaration, &root(0).child(&LOCKET))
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
            let storage = storages.find(|storage| storage.to_string() == address);
            Ok(storage.expect("a storage of the test").clone())
        };
        let made = Arc::new(OnceLock::new());
        let new = {
            let made = Arc::clone(&made);
            move |kernel| {
                let database = Database::reaching(kernel, reach);
                drop(made.set(Arc::clone(&database.shared)));
                database
            }
        };
        let stored = directories.state.join("kernel");
        fs::create_dir_all(&stored).expect("a directory");
        fs::write(
            stored.join("declarations"),
            schema::encode(&vec![sealed(declaration)]),
        )
        .expect("the first declaration is written");
        let kernel = Kernel::host(credential, endpoint, directories).native(native::DATABASE, new);
        let kernel = kernel.start().await.expect("the kernel starts");
        Process {
            kernel,
            shared: Arc::clone(made.get().expect("the kernel makes the database")),
            _directory: directory,
        }
    }

    /// Hands the kernel `declaration`, as a user of its host.
    async fn declare(&self, declaration: &Declaration) {
        let (program, incoming) = Incoming::in_memory();
        let request = Declare {
            declarations: vec![sealed(declaration)],
        };
        let call = Call {
            component: None,
            host: None,
            interface: Declare::INTERFACE,
            function: Declare::FUNCTION.to_owned(),
            values: schema::encode(&request),
        };
        let (answered, handed) = tokio::join!(
            self.kernel.answer(owner(), incoming),
            net::local::call(program, Message::from(call)),
        );
        answered.expect("the call is made");
        handed.expect("the declaration applies");
    }

    async fn reaches(&self, reached: impl Fn(&State) -> bool) -> State {
        let mut state = self.shared.state.subscribe();
        let reached = state.wait_for(|state| reached(state));
        let reached = timeout(Duration::from_secs(3600), reached).await;
        let state = reached.expect("within an hour").expect("the kernel runs");
        state.clone()
    }

    async fn runs(&self) {
        self.reaches(|state| *state == State::Running).await;
    }

    /// Appends `puts` to [`NOTES`].
    async fn append(&self, puts: Vec<Put>) -> Result<Position, Error> {
        let id = database::Id::new(SystemTime::now(), crate::random());
        self.append_as(id, puts).await
    }

    /// Makes the append `id` of `puts` to [`NOTES`].
    async fn append_as(&self, id: database::Id, puts: Vec<Put>) -> Result<Position, Error> {
        let shared = Arc::clone(&self.shared);
        let append = Append {
            id,
            topic: NOTES.to_string(),
            puts,
            cause: None,
        };
        shared.append(user(), NOTES, append).await
    }

    /// Returns each value of [`NOTES`].
    async fn values(&self) -> Vec<Vec<u8>> {
        values(&self.shared.open().expect("open").store).await
    }
}

fn numbers(count: u8) -> Vec<Vec<u8>> {
    (0..count).map(|value| vec![value]).collect()
}

fn local() -> [Place; 2] {
    [Place::memory(InMemory::new()), Place::folder()]
}

#[tokio::test(start_paused = true)]
async fn an_append_that_is_repeated_until_it_is_answered_is_stored_once() {
    for place in local() {
        let process = Process::start(&place, CLOUD, &declaration(&place, 1, CLOUD)).await;
        process.runs().await;
        place.faults.lost.store(11, SeqCst);
        for value in 0..24 {
            let id = database::Id::new(SystemTime::now(), value.into());
            while let Err(error) = process.append_as(id, vec![note("a", [value])]).await {
                assert!(error.is_transient(), "{error}");
                sleep(Duration::from_secs(1)).await;
            }
        }
        assert_eq!(process.values().await, numbers(24), "{}", place.storage);
    }
}

#[tokio::test(start_paused = true)]
async fn why_the_storage_does_not_answer_is_known_within_a_minute_and_the_log_opens_once_it_does() {
    let minute = Duration::from_secs(60);
    for silent in [false, true] {
        let place = Place::memory(InMemory::new());
        let why = match silent {
            true => "`file:///srv/locket`: the storage does not answer",
            false => "`file:///srv/locket`: the storage failed: Generic faulty error: no network",
        };
        let away = |away| match silent {
            true => place.faults.silent.store(away, SeqCst),
            false => place.faults.down.store(away, SeqCst),
        };
        let says = |state: &State| matches!(state, State::Restarting(said) if said == why);
        let declaration = declaration(&place, 1, CLOUD);
        let process = Process::start(&place, CLOUD, &declaration).await;
        process.runs().await;
        assert_matches!(process.append(vec![note("a", [0])]).await, Ok(_));

        away(true);
        let began = Instant::now();
        let refused = process.append(vec![note("a", [9])]).await;
        assert!(refused.expect_err("refused").is_transient());
        process.reaches(says).await;
        assert!(began.elapsed() < minute, "{:?}", began.elapsed());
        let refused = process.append(vec![note("a", [9])]).await;
        assert_matches!(refused, Err(Error::Stopped(said)) if said == why);
        sleep(10 * minute).await;
        away(false);
        let began = Instant::now();
        process.runs().await;
        assert!(began.elapsed() < minute, "{:?}", began.elapsed());
        assert_matches!(process.append(vec![note("a", [1])]).await, Ok(_));
        // The append that was refused may have arrived.
        let held = process.values().await;
        assert_eq!((&held[0], held.last()), (&vec![0], Some(&vec![1])));
        drop(process);

        away(true);
        let began = Instant::now();
        let process = Process::start(&place, CLOUD, &declaration).await;
        process.reaches(says).await;
        assert!(began.elapsed() < minute, "{:?}", began.elapsed());
        away(false);
        process.runs().await;
        assert_eq!(process.values().await, held);
    }
}

#[tokio::test(start_paused = true)]
async fn two_processes_that_both_have_the_log_take_turns_and_lose_no_event() {
    let place = Place::memory(InMemory::new());
    let declaration = declaration(&place, 1, CLOUD);
    let first = Process::start(&place, CLOUD, &declaration).await;
    first.runs().await;
    let second = Process::start(&place, CLOUD, &declaration).await;
    second.runs().await;
    let mut stored = Vec::new();
    for value in 0..60 {
        for (process, value) in [(&first, value), (&second, 100 + value)] {
            if process.append(vec![note("a", [value])]).await.is_ok() {
                stored.push(vec![value]);
            }
        }
        sleep(Duration::from_secs(60)).await;
    }
    for of in [0..100, 100..200] {
        let own = stored.iter().filter(|value| of.contains(&value[0]));
        assert!(own.count() > 10, "{stored:?}");
    }
    first.kernel.stop().await;
    second.kernel.stop().await;
    let held = values(&place.open().await.store).await;
    assert_eq!(held, stored);
}

#[tokio::test(start_paused = true)]
async fn a_process_takes_the_log_at_once_from_one_that_ended_without_a_word() {
    let objects = InMemory::new();
    for value in 0..5 {
        let place = Place::memory(objects.clone());
        let process = Process::start(&place, CLOUD, &declaration(&place, 1, CLOUD)).await;
        let began = Instant::now();
        process.runs().await;
        assert!(began.elapsed() < Duration::from_secs(1));
        assert_matches!(process.append(vec![note("a", [value])]).await, Ok(_));
        assert_eq!(process.values().await, numbers(value + 1));
        // The power goes: nothing that it does from now on arrives, its closing of the log either.
        place.faults.down.store(true, SeqCst);
    }
}

#[tokio::test(start_paused = true)]
async fn another_storage_has_a_log_of_its_own_and_the_one_before_keeps_its() {
    let places = ["gs://one", "gs://other"].map(|address| {
        let (storage, faults) = Faulty::bucket(address, InMemory::new());
        Place::new(storage, faults, None)
    });
    let [one, other] = &places;
    let process = Process::among(&places, CLOUD, &declaration(one, 1, CLOUD)).await;
    process.runs().await;
    assert_matches!(process.append(vec![note("a", [0])]).await, Ok(_));
    // It is left also where it does not answer.
    one.faults.down.store(true, SeqCst);
    for (serial, place, before) in [(2, other, vec![]), (3, one, vec![vec![0]])] {
        process.declare(&declaration(place, serial, CLOUD)).await;
        process.reaches(|state| *state != State::Running).await;
        one.faults.down.store(false, SeqCst);
        process.runs().await;
        assert_eq!(process.values().await, before);
        assert_matches!(process.append(vec![note("a", [1])]).await, Ok(_));
    }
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
        assert_matches!(process.append(vec![note("a", [value])]).await, Ok(_));
    }
    drop(process);
    // The next one reads the events from the storage's tables.
    let process = Process::start(&place, CLOUD, &declared).await;
    process.runs().await;
    let shared = &process.shared;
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
        let open = place.open().await;
        time += 1000;
        for number in opening * 5..opening * 5 + 5 {
            let file = open
                .files
                .store(contents(vec![number; 10]), time, &open.store)
                .await;
            let mut puts = puts(number);
            puts[0].file = Some(file.expect("stored"));
            assert_matches!(append(&open.store, &puts).await, Ok(_));
            *place.faults.acknowledged.lock() += 1;
        }
        let topics = [(NOTES, Retention::Forever)].into();
        open.store.retain(time, &topics).await.expect("retained");
        if opening > 0 {
            open.store.close().await;
        }
    }
    let moments = place.faults.moments.lock().take().expect("recorded");
    assert!(moments.len() > 60, "{}", moments.len());
    for moment in moments {
        let left = Place::memory(moment.objects);
        let open = left.open().await;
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
