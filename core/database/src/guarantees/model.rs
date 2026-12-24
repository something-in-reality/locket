//! A model of the store: the events it keeps as appends and retention make them, against which
//! proptest-state-machine checks [`Store`] over sequences of both, with the store opened again between
//! them, whether it was closed or not.

use std::collections::BTreeMap;

use object_store::memory::InMemory;
use proptest::prelude::*;
use proptest_state_machine::{ReferenceStateMachine, StateMachineTest, prop_state_machine};
use schema::database::{Conflict, Expected, Position, Put, Start};
use schema::test::user;
use schema::{Retention, TopicName};
use tokio::runtime::Runtime;

use super::Place;
use crate::store::{Appended, Store};

/// A compacted topic of the model.
const COMPACTED: TopicName = TopicName::from_static("test.compacted.v1");

/// A topic of the model that keeps its events for a minute.
const PERIOD: TopicName = TopicName::from_static("test.period.v1");

/// The keys of the model: none, and two.
const KEYS: [Option<&str>; 3] = [None, Some("a"), Some("b")];

/// Returns the retention of a topic of the model.
fn retention(topic: &TopicName) -> Retention {
    match *topic == PERIOD {
        true => Retention::Period(60),
        false => Retention::Compact,
    }
}

/// An event of the model.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Event {
    topic: TopicName,
    key: Option<String>,
    value: Option<Vec<u8>>,
    time: u64,
}

/// The store as the model has it: each event it keeps by position, the last
/// position, the clock, and what the last append answered.
#[derive(Debug, Clone)]
struct Model {
    kept: BTreeMap<Position, Event>,
    last: Position,
    time: u64,
    answer: Option<Appended>,
}

/// What a test does to the store.
#[derive(Debug, Clone)]
enum Transition {
    /// Appends `puts` to `topic` once `elapsed` milliseconds pass.
    Append {
        elapsed: u64,
        topic: TopicName,
        puts: Vec<Put>,
    },
    /// Applies the topics' retention once `elapsed` milliseconds pass.
    Retain { elapsed: u64 },
    /// Opens the store again once `elapsed` milliseconds pass, closed before or not, then applies the
    /// topics' retention, as the database does.
    Reopen { elapsed: u64, closes: bool },
}

impl Model {
    /// Returns the position of the newest event of `key` of `topic`, if that event has a value.
    fn valued(&self, topic: &TopicName, key: Option<&str>) -> Option<Position> {
        let mut events = self.kept.iter().rev();
        let newest = events.find(|(_, event)| event.topic == *topic && event.key.as_deref() == key);
        let valued = newest.filter(|(_, event)| event.value.is_some());
        valued.map(|(position, _)| *position)
    }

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

    /// Appends `puts` to `topic` at the model's time, unless a condition does not hold.
    fn append(&mut self, topic: &TopicName, puts: &[Put]) -> Appended {
        for (index, put) in puts.iter().enumerate() {
            let newest = self.valued(topic, put.key.as_deref());
            let holds = |expected| Expected::of(newest) == expected;
            if !put.expected.is_none_or(holds) {
                let index = u32::try_from(index).expect("a few puts");
                return Err(Conflict { index, newest });
            }
        }
        let first = self.last.next();
        for put in puts {
            self.add(Event {
                topic: topic.clone(),
                key: put.key.clone(),
                value: put.value.clone(),
                time: self.time,
            });
        }
        Ok(first)
    }

    /// Deletes each event but the newest of its key of the compacted topic, and each older than its
    /// topic's period, and appends a removal of each key whose newest value that deletes.
    fn retain(&mut self) {
        let deletes = |position: Position, event: &Event| match retention(&event.topic) {
            Retention::Forever => false,
            Retention::Compact => !self.is_newest(position, event),
            Retention::Period(seconds) => event.time + seconds * 1000 < self.time,
        };
        let deleted: Vec<(Position, Event)> = (self.kept.iter())
            .filter(|(position, event)| deletes(**position, event))
            .map(|(position, event)| (*position, event.clone()))
            .collect();
        let valued = (deleted.iter())
            .filter(|(position, event)| event.value.is_some() && self.is_newest(*position, event));
        let removed: Vec<Event> = valued
            .map(|(_, event)| Event {
                value: None,
                time: self.time,
                ..event.clone()
            })
            .collect();
        for (position, _) in deleted {
            self.kept.remove(&position);
        }
        for removal in removed {
            self.add(removal);
        }
    }
}

impl ReferenceStateMachine for Model {
    type State = Model;
    type Transition = Transition;

    fn init_state() -> BoxedStrategy<Model> {
        let model = Model {
            kept: BTreeMap::new(),
            // Its first opening gives one.
            last: Position::from(1),
            time: 0,
            answer: None,
        };
        Just(model).boxed()
    }

    fn transitions(state: &Model) -> BoxedStrategy<Transition> {
        let model = state.clone();
        let put = (0..3_usize, any::<Option<u8>>(), 0..4_u8);
        let puts = (0..2_usize, proptest::collection::vec(put, 1..4));
        let puts = puts.prop_map(move |(topic, puts)| {
            let topic = [COMPACTED, PERIOD][topic].clone();
            let put = |(key, value, condition): (usize, Option<u8>, u8)| {
                let key = KEYS[key];
                let newest = model.valued(&topic, key);
                Put {
                    key: key.map(str::to_owned),
                    value: value.map(|value| vec![value]),
                    file: None,
                    expected: match condition {
                        0 => None,
                        1 => Some(Expected::Absent),
                        2 => Some(Expected::of(newest)),
                        _ => Some(Expected::Newest(newest.unwrap_or_default().next())),
                    },
                }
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
        prop_oneof![3 => append, 1 => retain, 1 => reopen].boxed()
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
                state.answer = Some(state.append(topic, puts));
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
    place: Place,
}

/// The store, tested against [`Model`] in a folder or in memory.
struct Modelled<const FOLDER: bool>;

/// Returns the events of `topic` in `store` from `start`, by position.
async fn events(store: &Store, topic: &TopicName, mut start: Start) -> BTreeMap<Position, Event> {
    let mut events = BTreeMap::new();
    loop {
        let page = store.page(topic, None, start).await.expect("a page");
        events.extend(page.events.into_iter().map(|record| {
            let event = Event {
                topic: topic.clone(),
                key: record.key,
                value: record.value,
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

/// Asserts that `store` holds what `model` keeps.
async fn assert_holds(store: &Store, model: &Model) {
    let (mut every, mut newest) = (BTreeMap::new(), BTreeMap::new());
    for topic in [COMPACTED, PERIOD] {
        every.extend(events(store, &topic, Start::All).await);
        newest.extend(events(store, &topic, Start::Newest).await);
    }
    assert_eq!(every, model.kept);
    every.retain(|position, event| event.value.is_some() && model.is_newest(*position, event));
    assert_eq!(newest, every);
}

fn topics() -> BTreeMap<TopicName, Retention> {
    BTreeMap::from([COMPACTED, PERIOD].map(|topic| (topic.clone(), retention(&topic))))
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
            place,
        }
    }

    fn apply(mut tested: Tested, model: &Model, transition: Transition) -> Tested {
        let Tested {
            runtime,
            store,
            place,
        } = &mut tested;
        let by = user();
        runtime.block_on(async {
            match transition {
                Transition::Append { topic, puts, .. } => {
                    let answer = store.append(&by, model.time, &topic, &puts, None).await;
                    assert_eq!(Some(answer.expect("appended")), model.answer);
                }
                Transition::Retain { .. } => {
                    let retained = store.retain(&by, model.time, &topics()).await;
                    retained.expect("retained");
                }
                Transition::Reopen { closes, .. } => {
                    if closes {
                        store.close().await;
                    }
                    let opened = Store::open(&place.storage, 0).await;
                    *store = opened.expect("the store opens again");
                    store.begin(model.time).await.expect("it goes on");
                    let retained = store.retain(&by, model.time, &topics()).await;
                    retained.expect("retained");
                }
            }
        });
        tested
    }

    fn check_invariants(tested: &Tested, model: &Model) {
        assert_eq!(*tested.store.stored().borrow(), model.last);
        tested.runtime.block_on(assert_holds(&tested.store, model));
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
