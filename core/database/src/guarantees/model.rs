//! A model of the log and the files: what appends, uploads, retention and sweeps leave of them, against
//! which proptest-state-machine checks [`Store`] and [`Files`] over sequences of these, with the log
//! opened again between them, whether it was closed or not.

use std::assert_matches;
use std::collections::BTreeMap;

use object_store::memory::InMemory;
use proptest::prelude::*;
use proptest_state_machine::{ReferenceStateMachine, StateMachineTest, prop_state_machine};
use schema::database::{File, Hash, Id, Position, Put, Start};
use schema::test::user;
use schema::{Retention, TopicName};
use tokio::runtime::Runtime;

use super::{Place, collected, contents};
use crate::error::Error;
use crate::files::Files;
use crate::store::{Store, WEEK};

/// A topic of the model that keeps the newest event of each key alone.
const NEWEST: TopicName = TopicName::from_static("test.newest.v1");

/// A topic of the model that keeps an event for a minute after the next of its key.
const PERIOD: TopicName = TopicName::from_static("test.period.v1");

/// The keys of the model: none, and two.
const KEYS: [Option<&str>; 3] = [None, Some("a"), Some("b")];

/// Returns the retention of a topic of the model.
fn retention(topic: &TopicName) -> Retention {
    Retention::Period(if *topic == PERIOD { 60 } else { 0 })
}

/// An event of the model.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Event {
    topic: TopicName,
    key: Option<String>,
    value: Option<Vec<u8>>,
    /// The number of its file.
    file: Option<usize>,
    time: u64,
}

/// An event to append.
#[derive(Debug, Clone)]
struct Draft {
    key: Option<&'static str>,
    value: Option<u8>,
    /// The number of its file, which may be of none.
    file: Option<usize>,
}

/// What is left of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Left {
    /// All, since it was stored at this time.
    Kept(u64),
    /// Its bytes: the log has forgotten it.
    Forgotten,
    Nothing,
}

/// The store as the model has it: each event it keeps by position, each file by number, the last
/// position, the clock, and what the last append answered.
#[derive(Debug, Clone)]
struct Model {
    kept: BTreeMap<Position, Event>,
    files: Vec<Left>,
    /// Each append that was answered: its time, and the position of its first event.
    appends: Vec<(u64, Position)>,
    last: Position,
    time: u64,
    answer: Option<Position>,
}

/// What a test does to the store.
#[derive(Debug, Clone)]
enum Transition {
    /// Appends `puts` to `topic` once `elapsed` milliseconds pass.
    Append {
        elapsed: u64,
        topic: TopicName,
        puts: Vec<Draft>,
    },
    /// Makes the append of this number again, if there is one, once `elapsed` milliseconds pass.
    Repeat { elapsed: u64, number: usize },
    /// Stores a file once `elapsed` milliseconds pass.
    Store { elapsed: u64 },
    /// Deletes the files that no event names once `elapsed` milliseconds pass, or only has the log
    /// forget them, as where the process ends between the two.
    Sweep { elapsed: u64, ends: bool },
    /// Applies the topics' retention once `elapsed` milliseconds pass.
    Retain { elapsed: u64 },
    /// Opens the store again once `elapsed` milliseconds pass, closed before or not, then applies the
    /// topics' retention, as the database does.
    Reopen { elapsed: u64, closes: bool },
}

impl Model {
    /// Returns whether the event at `position` is the newest of its key.
    fn is_newest(&self, position: Position, event: &Event) -> bool {
        let mut later = self.kept.range(position.next()..);
        !later.any(|(_, later)| later.topic == event.topic && later.key == event.key)
    }

    /// Adds `event` at the next position.
    fn add(&mut self, event: Event) {
        self.last = self.last.next();
        self.kept.insert(self.last, event);
    }

    /// Appends `puts` to `topic` at the model's time, and returns the position of the first, or `None`
    /// where one names a file that is not kept.
    fn append(&mut self, topic: &TopicName, puts: &[Draft]) -> Option<Position> {
        let is_kept = |file| matches!(self.files.get(file), Some(Left::Kept(_)));
        if !puts.iter().filter_map(|put| put.file).all(is_kept) {
            return None;
        }
        let first = self.last.next();
        for put in puts {
            self.add(Event {
                topic: topic.clone(),
                key: put.key.map(str::to_owned),
                value: put.value.map(|value| vec![value]),
                file: put.file,
                time: self.time,
            });
        }
        self.appends.push((self.time, first));
        Some(first)
    }

    /// Returns the answer of the append `number`, which is not older than a week.
    fn repeat(&self, number: usize) -> Option<Position> {
        let (time, first) = *self.appends.get(number)?;
        (time + WEEK >= self.time).then_some(first)
    }

    /// Forgets each file that no event names a week after it was stored, and `deletes` the bytes of all
    /// that are forgotten.
    fn sweep(&mut self, deletes: bool) {
        for (number, left) in self.files.iter_mut().enumerate() {
            let is_named = self.kept.values().any(|event| event.file == Some(number));
            if matches!(*left, Left::Kept(time) if time + WEEK < self.time) && !is_named {
                *left = Left::Forgotten;
            }
            if deletes && *left == Left::Forgotten {
                *left = Left::Nothing;
            }
        }
    }

    /// Deletes each event that the next of its key replaced longer ago than its topic's retention.
    fn retain(&mut self) {
        let every = self.kept.clone();
        self.kept.retain(|position, event| {
            let mut later = every.range(position.next()..).map(|(_, later)| later);
            let next = later.find(|it| it.topic == event.topic && it.key == event.key);
            match (next, retention(&event.topic)) {
                (Some(next), Retention::Period(seconds)) => next.time + seconds * 1000 > self.time,
                _ => true,
            }
        });
    }
}

impl ReferenceStateMachine for Model {
    type State = Model;
    type Transition = Transition;

    fn init_state() -> BoxedStrategy<Model> {
        let model = Model {
            kept: BTreeMap::new(),
            files: Vec::new(),
            appends: Vec::new(),
            // Its first opening gives one.
            last: Position::from(1),
            time: 0,
            answer: None,
        };
        Just(model).boxed()
    }

    fn transitions(_: &Model) -> BoxedStrategy<Transition> {
        let file = proptest::option::weighted(0.3, 0..8_usize);
        let put = (0..3_usize, any::<Option<u8>>(), file);
        let puts = (0..2_usize, proptest::collection::vec(put, 1..4));
        let puts = puts.prop_map(|(topic, puts)| {
            let topic = [NEWEST, PERIOD][topic].clone();
            let put = |(key, value, file)| Draft {
                key: KEYS[key],
                value,
                file,
            };
            let puts = puts.into_iter().map(put).collect();
            (topic, puts)
        });
        let append = (0..40_000_u64, puts);
        let append = append.prop_map(|(elapsed, (topic, puts))| Transition::Append {
            elapsed,
            topic,
            puts,
        });
        let retain = (0..90_000_u64).prop_map(|elapsed| Transition::Retain { elapsed });
        let reopen = (0..90_000_u64, any::<bool>());
        let reopen = reopen.prop_map(|(elapsed, closes)| Transition::Reopen { elapsed, closes });
        let repeat = (0..WEEK / 2, 0..6_usize);
        let repeat = repeat.prop_map(|(elapsed, number)| Transition::Repeat { elapsed, number });
        let store = (0..40_000_u64).prop_map(|elapsed| Transition::Store { elapsed });
        let sweep = (0..2 * WEEK, any::<bool>());
        let sweep = sweep.prop_map(|(elapsed, ends)| Transition::Sweep { elapsed, ends });
        prop_oneof![
            3 => append,
            1 => repeat,
            2 => store,
            1 => sweep,
            1 => retain,
            1 => reopen
        ]
        .boxed()
    }

    fn apply(mut state: Model, transition: &Transition) -> Model {
        state.answer = None;
        match transition {
            Transition::Append {
                elapsed,
                topic,
                puts,
            } => {
                state.time += elapsed;
                state.answer = state.append(topic, puts);
            }
            Transition::Repeat { elapsed, number } => {
                state.time += elapsed;
                state.answer = state.repeat(*number);
            }
            Transition::Store { elapsed } => {
                state.time += elapsed;
                state.files.push(Left::Kept(state.time));
            }
            Transition::Sweep { elapsed, ends } => {
                state.time += elapsed;
                state.sweep(*ends);
            }
            Transition::Retain { elapsed } => {
                state.time += elapsed;
                state.retain();
            }
            Transition::Reopen { elapsed, .. } => {
                state.time += elapsed;
                state.last = state.last.next().max(Position::from(state.time));
                state.retain();
            }
        }
        state
    }
}

/// A store in a storage of its own: a folder, or a bucket in memory.
struct Tested {
    runtime: Runtime,
    store: Store,
    files: Files,
    /// The files by the numbers that the model gives them.
    stored: Vec<File>,
    /// The id and the topic of each append that was answered.
    appends: Vec<(Id, TopicName)>,
    place: Place,
}

/// The store, tested against [`Model`] in a folder or in memory.
struct Modelled<const FOLDER: bool>;

/// Returns the events of `topic` in `store` from `start`, by position, with their files as numbers
/// of `files`.
async fn events(
    store: &Store,
    files: &[File],
    topic: &TopicName,
    mut start: Start,
) -> BTreeMap<Position, Event> {
    let number = |file| files.iter().position(|stored| *stored == file);
    let mut events = BTreeMap::new();
    loop {
        let page = store.page(topic, None, start).await.expect("a page");
        events.extend(page.events.into_iter().map(|record| {
            let event = Event {
                topic: topic.clone(),
                key: record.key,
                value: record.value,
                file: (record.file).map(|file| number(file).expect("a file that was stored")),
                time: record.time,
            };
            (record.position, event)
        }));
        if page.last {
            return events;
        }
        start = Start::After(page.next);
    }
}

/// Asserts that `store` holds what `model` keeps, whose files are `files`.
async fn assert_holds(store: &Store, files: &[File], model: &Model) {
    let (mut every, mut newest) = (BTreeMap::new(), BTreeMap::new());
    for topic in [NEWEST, PERIOD] {
        every.extend(events(store, files, &topic, Start::All).await);
        newest.extend(events(store, files, &topic, Start::Newest).await);
    }
    assert_eq!(every, model.kept);
    every.retain(|position, event| event.value.is_some() && model.is_newest(*position, event));
    assert_eq!(newest, every);
}

fn topics() -> BTreeMap<TopicName, Retention> {
    BTreeMap::from([NEWEST, PERIOD].map(|topic| (topic.clone(), retention(&topic))))
}

impl<const FOLDER: bool> StateMachineTest for Modelled<FOLDER> {
    type SystemUnderTest = Tested;
    type Reference = Model;

    fn init_test(_: &Model) -> Tested {
        let mut runtime = tokio::runtime::Builder::new_current_thread();
        let runtime = runtime.enable_all().build().expect("a runtime");
        let place = match FOLDER {
            true => Place::folder(),
            false => Place::memory(InMemory::new()),
        };
        let store = runtime.block_on(async {
            let store = Store::open(&place.storage, 0).await?;
            store.begin(0).await.map(|()| store)
        });
        let store = store.expect("the store opens");
        Tested {
            runtime,
            store,
            files: Files::new(place.storage.clone()).expect("the files"),
            stored: Vec::new(),
            appends: Vec::new(),
            place,
        }
    }

    fn apply(mut tested: Tested, model: &Model, transition: Transition) -> Tested {
        let Tested {
            runtime,
            store,
            files,
            stored,
            appends,
            place,
        } = &mut tested;
        let by = user();
        runtime.block_on(async {
            match transition {
                Transition::Append { topic, puts, .. } => {
                    let unstored = File {
                        id: Id(model.time, 0),
                        hash: Hash::of(b""),
                        size: 0,
                    };
                    let puts = puts.into_iter().map(|put| Put {
                        key: put.key.map(str::to_owned),
                        value: put.value.map(|value| vec![value]),
                        file: (put.file)
                            .map(|number| stored.get(number).copied().unwrap_or(unstored)),
                    });
                    let puts: Vec<Put> = puts.collect();
                    let id = Id(model.time, u64::from(model.last));
                    let answer = store.append(&by, model.time, id, &topic, &puts, None).await;
                    match model.answer {
                        Some(first) => {
                            assert_eq!(answer.expect("appended"), first);
                            appends.push((id, topic));
                        }
                        None => assert_matches!(answer, Err(Error::Unstored(_))),
                    }
                }
                Transition::Repeat { number, .. } => {
                    let Some((id, topic)) = appends.get(number) else {
                        return;
                    };
                    let answer = store.append(&by, model.time, *id, topic, &[], None).await;
                    match model.answer {
                        Some(first) => assert_eq!(answer.expect("known"), first),
                        None => assert_matches!(answer, Err(Error::Old(_))),
                    }
                }
                Transition::Store { .. } => {
                    let bytes = stored.len().to_string();
                    let file = files.store(contents(bytes), model.time, store).await;
                    stored.push(file.expect("stored"));
                }
                Transition::Sweep { ends: true, .. } => {
                    files.sweep(model.time, store).await.expect("swept");
                }
                Transition::Sweep { ends: false, .. } => {
                    let forgotten = store.forget(model.time).await;
                    forgotten.expect("forgotten");
                }
                Transition::Retain { .. } => {
                    let retained = store.retain(model.time, &topics()).await;
                    retained.expect("retained");
                }
                Transition::Reopen { closes, .. } => {
                    if closes {
                        store.close().await;
                    }
                    let opened = Store::open(&place.storage, 0).await;
                    *store = opened.expect("the store opens again");
                    store.begin(model.time).await.expect("it goes on");
                    let retained = store.retain(model.time, &topics()).await;
                    retained.expect("retained");
                }
            }
        });
        tested
    }

    fn check_invariants(tested: &Tested, model: &Model) {
        assert_eq!(*tested.store.stored().borrow(), model.last);
        tested.runtime.block_on(async {
            assert_holds(&tested.store, &tested.stored, model).await;
            for (number, (file, left)) in tested.stored.iter().zip(&model.files).enumerate() {
                let read = tested.files.read(*file, 0).await.expect("read");
                assert_eq!(read.is_some(), *left != Left::Nothing, "file {number}");
                if let Some(read) = read {
                    let read = collected(read).await.expect("whole");
                    assert_eq!(read, number.to_string().into_bytes());
                }
            }
        });
    }
}

prop_state_machine! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn the_store_in_a_bucket_keeps_the_events_its_model_keeps(
        sequential 1..20 => Modelled<false>
    );
}

prop_state_machine! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    #[test]
    fn the_store_in_a_folder_keeps_the_events_its_model_keeps(
        sequential 1..20 => Modelled<true>
    );
}
