//! A model of the store: the events it keeps as appends and retention make them, against which
//! proptest-state-machine checks [`Store`] over sequences of both, with the store closed and opened
//! again between them. At each step, what a power cut leaves of the directory opens too, and holds
//! the same events.

use std::collections::BTreeMap;
use std::path::Path;

use proptest::prelude::*;
use proptest_state_machine::{ReferenceStateMachine, StateMachineTest, prop_state_machine};
use schema::database::{Conflict, Expected, Position, Put, Start};
use schema::test::alice;
use schema::{Retention, TopicName};

use crate::disk::cut;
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

/// The store as the model has it: each event it keeps and each it ever had, by position, the last
/// position, the clock, and what the last append answered.
#[derive(Debug, Clone, Default)]
struct Model {
    kept: BTreeMap<Position, Event>,
    appended: BTreeMap<Position, Event>,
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
    /// Closes the store and opens it again once `elapsed` milliseconds pass, then applies the
    /// topics' retention, as the database does.
    Reopen { elapsed: u64 },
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
        self.kept.insert(self.last, event.clone());
        self.appended.insert(self.last, event);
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
        Just(Model::default()).boxed()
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
        let reopen = (0..90_000_u64).prop_map(|elapsed| Transition::Reopen { elapsed });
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
            Transition::Reopen { elapsed } => {
                state.time += elapsed;
                state.last = state.last.max(Position::from(state.time));
                state.retain();
            }
        }
        state
    }
}

/// A store in a directory of its own.
struct Tested {
    store: Store,
    directory: tempfile::TempDir,
}

/// The store, tested against [`Model`].
struct Modelled;

/// Returns each event that `store` holds, by position.
fn events(store: &Store) -> BTreeMap<Position, Event> {
    let mut events = BTreeMap::new();
    for topic in [COMPACTED, PERIOD] {
        let mut start = Start::All;
        loop {
            let page = store.page(&topic, None, start).expect("a page");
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
                break;
            }
            start = Start::After(page.next);
        }
    }
    events
}

/// Asserts that the store in `directory` opens with every event `model` keeps, and with none it
/// never had: a deleted event may be there until the file is written again.
fn assert_opens(directory: &Path, model: &Model) {
    let store = Store::open(directory, model.time).expect("the store opens");
    let events = events(&store);
    let had = |(position, event)| model.appended.get(position) == Some(event);
    assert!(events.iter().all(had), "{events:?}");
    let has = |(position, _): (&Position, _)| events.contains_key(position);
    assert!(model.kept.iter().all(has), "{events:?}");
}

impl StateMachineTest for Modelled {
    type SystemUnderTest = Tested;
    type Reference = Model;

    fn init_test(_: &Model) -> Tested {
        cut::record();
        let directory = tempfile::tempdir().expect("a directory");
        let store = Store::open(directory.path(), 0).expect("the store opens");
        Tested { store, directory }
    }

    fn apply(tested: Tested, model: &Model, transition: Transition) -> Tested {
        let by = alice();
        let Tested {
            mut store,
            directory,
        } = tested;
        match transition {
            Transition::Append { topic, puts, .. } => {
                let answer = store.append(by, model.time, &topic, puts, None);
                assert_eq!(Some(answer.expect("appended")), model.answer);
            }
            Transition::Retain { .. } => {
                let retained = store.retain(&by, model.time, retention);
                retained.expect("retained");
            }
            Transition::Reopen { .. } => {
                drop(store);
                store = Store::open(directory.path(), model.time).expect("the store opens again");
                let retained = store.retain(&by, model.time, retention);
                retained.expect("retained");
            }
        }
        Tested { store, directory }
    }

    fn check_invariants(tested: &Tested, model: &Model) {
        assert_eq!(*tested.store.stored().borrow(), model.last);
        assert_eq!(events(&tested.store), model.kept);
        let left = tempfile::tempdir().expect("a directory");
        cut::power(tested.directory.path(), left.path());
        assert_opens(left.path(), model);
    }
}

prop_state_machine! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn the_store_keeps_the_events_its_model_keeps_across_reopening_and_power_cuts(
        sequential 1..20 => Modelled
    );
}
