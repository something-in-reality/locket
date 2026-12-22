//! A model of the primary's store: the events it keeps as appends and retention make them,
//! against which proptest-state-machine checks [`Store`] over sequences of both, with the store
//! closed and opened again between them.

use std::collections::BTreeMap;

use proptest::prelude::*;
use proptest_state_machine::{ReferenceStateMachine, StateMachineTest, prop_state_machine};
use schema::database::{Body, Conflict, Expected, Offset, Put};
use schema::{Principal, Retention, TopicName};

use super::{Appended, Epoch, Store};

/// A compacted topic of the model.
const COMPACTED: TopicName = TopicName::from_static("test.compacted.v1");

/// A topic of the model that keeps its events for a minute.
const PERIOD: TopicName = TopicName::from_static("test.period.v1");

/// The keys of the model: none, and two.
const KEYS: [Option<&str>; 3] = [None, Some("a"), Some("b")];

/// Returns the topics of the model with their retention.
fn topics() -> BTreeMap<TopicName, Retention> {
    BTreeMap::from([
        (COMPACTED, Retention::Compact),
        (PERIOD, Retention::Period(60)),
    ])
}

/// An event the model keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Event {
    topic: TopicName,
    key: Option<String>,
    value: Option<Vec<u8>>,
    time: u64,
}

/// The store as the model has it: each event it keeps by offset, the last offset, the clock, and
/// what the last append answered.
#[derive(Debug, Clone, Default)]
struct Model {
    events: BTreeMap<Offset, Event>,
    offset: Offset,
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
        puts: Vec<Put<Body>>,
    },
    /// Applies the topics' retention once `elapsed` milliseconds pass.
    Retain { elapsed: u64 },
    /// Closes the store and opens it again from its directory, as a restart does.
    Reopen,
}

impl Model {
    /// Returns the offset of the newest event of `key` of `topic`, if that event has a value.
    fn valued(&self, topic: &TopicName, key: Option<&str>) -> Option<Offset> {
        let mut events = self.events.iter().rev();
        let newest = events.find(|(_, event)| event.topic == *topic && event.key.as_deref() == key);
        newest
            .filter(|(_, event)| event.value.is_some())
            .map(|(offset, _)| *offset)
    }

    /// Returns whether the event at `offset` is the newest of its key.
    fn is_newest(&self, offset: Offset, event: &Event) -> bool {
        let later = self.events.range(offset.next()..);
        !later
            .into_iter()
            .any(|(_, later)| later.topic == event.topic && later.key == event.key)
    }

    /// Adds `event` at the next offset; in a compacted topic, it deletes the older events of its
    /// key.
    fn add(&mut self, event: Event) {
        if topics().get(&event.topic) == Some(&Retention::Compact) {
            self.events
                .retain(|_, older| older.topic != event.topic || older.key != event.key);
        }
        self.offset = self.offset.next();
        self.events.insert(self.offset, event);
    }

    /// Appends `puts` to `topic` at the model's time, unless a condition does not hold.
    fn append(&mut self, topic: &TopicName, puts: &[Put<Body>]) -> Appended {
        for (index, put) in puts.iter().enumerate() {
            let newest = self.valued(topic, put.key.as_deref());
            if put
                .expected
                .is_some_and(|expected| expected != Expected::of(newest))
            {
                let index = u32::try_from(index).expect("a few puts");
                return Err(Conflict { index, newest });
            }
        }
        let first = self.offset.next();
        for put in puts {
            let event = Event {
                topic: topic.clone(),
                key: put.key.clone(),
                value: put.value.clone(),
                time: self.time,
            };
            self.add(event);
        }
        Ok(first)
    }

    /// Deletes the events each topic's period outlives at the model's time, and appends a removal
    /// of each key whose newest value that deletes.
    fn retain(&mut self) {
        let mut removed = Vec::new();
        for (topic, retention) in topics() {
            let deleted: Vec<(Offset, Event)> = (self.events.iter())
                .filter(|(_, event)| event.topic == topic)
                .filter(|(_, event)| match retention {
                    Retention::Forever | Retention::Compact => false,
                    Retention::Period(seconds) => event.time + seconds * 1000 < self.time,
                })
                .map(|(offset, event)| (*offset, event.clone()))
                .collect();
            for (offset, event) in &deleted {
                if event.value.is_some() && self.is_newest(*offset, event) {
                    removed.push((topic.clone(), event.key.clone()));
                }
            }
            for (offset, _) in deleted {
                self.events.remove(&offset);
            }
        }
        for (topic, key) in removed {
            let time = self.time;
            self.add(Event {
                topic,
                key,
                value: None,
                time,
            });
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
        let last = u64::from(state.offset) + 1;
        let put = (0..3_usize, any::<Option<u8>>(), 0..4_u8, 0..=last);
        let puts = (0..2_usize, proptest::collection::vec(put, 1..4));
        let puts = puts.prop_map(move |(topic, puts)| {
            let topic = [COMPACTED, PERIOD][topic].clone();
            let put = |(key, value, condition, offset): (usize, Option<u8>, u8, u64)| {
                let key = KEYS[key];
                let expected = match condition {
                    0 => None,
                    1 => Some(Expected::Absent),
                    2 => Some(Expected::of(model.valued(&topic, key))),
                    _ => Some(Expected::Newest(Offset::from(offset))),
                };
                Put {
                    key: key.map(str::to_owned),
                    value: value.map(|value| vec![value]),
                    body: None,
                    expected,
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
        prop_oneof![3 => append, 1 => retain, 1 => Just(Transition::Reopen)].boxed()
    }

    fn apply(mut state: Model, transition: &Transition) -> Model {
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
                state.answer = None;
                state.retain();
            }
            Transition::Reopen => state.answer = None,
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

impl StateMachineTest for Modelled {
    type SystemUnderTest = Tested;
    type Reference = Model;

    fn init_test(_: &Model) -> Tested {
        let directory = tempfile::tempdir().expect("a directory");
        let store = Store::open(directory.path()).expect("the store opens");
        Tested { store, directory }
    }

    fn apply(tested: Tested, model: &Model, transition: Transition) -> Tested {
        let operator = Principal::Operator;
        match transition {
            Transition::Append { topic, puts, .. } => {
                let answer =
                    tested
                        .store
                        .append(Epoch(1), &operator, model.time, &topic, &puts, &topics());
                assert_eq!(Some(answer.expect("appended")), model.answer);
            }
            Transition::Retain { .. } => {
                let retained = tested
                    .store
                    .retain(&operator, Epoch(1), model.time, &topics());
                retained.expect("retained");
            }
            Transition::Reopen => {
                let Tested { store, directory } = tested;
                drop(store);
                let store = Store::open(directory.path()).expect("the store opens again");
                return Tested { store, directory };
            }
        }
        tested
    }

    fn check_invariants(tested: &Tested, model: &Model) {
        let view = tested.store.view();
        let upto = view.offset().expect("an offset");
        assert_eq!((upto, tested.store.offset()), (model.offset, model.offset));
        let mut events = BTreeMap::new();
        let mut reached = Offset::ZERO;
        while reached < upto {
            let (page, next) = view.log(reached, upto).expect("a page");
            for record in page {
                let event = Event {
                    topic: record.topic,
                    key: record.key,
                    value: record.value,
                    time: record.time,
                };
                events.insert(record.offset, event);
            }
            reached = next;
        }
        assert_eq!(events, model.events);
        for topic in [COMPACTED, PERIOD] {
            for key in KEYS {
                let valued = tested.store.valued(&topic, key).expect("an offset");
                assert_eq!(valued, model.valued(&topic, key), "{topic} {key:?}");
            }
        }
    }
}

prop_state_machine! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn the_store_keeps_the_events_its_model_keeps_across_reopening(sequential 1..20 => Modelled);
}
