//! The laws of [`run`](crate::run), of a controller of numbers in a world that fails, loses answers
//! and stops at any point.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::time::Duration;

use futures::{FutureExt as _, StreamExt as _, stream};
use locket::controller::Part;
use locket::schema::database::Position;
use locket::schema::resource::{self, Key, Resource, Stage};
use locket::schema::test::LAPTOP;
use locket::schema::{Error, Name, Result};
use proptest::collection::{btree_map, vec};
use proptest::prelude::*;
use serde::Serialize;

use crate::events::{Events, World};
use crate::run::{Following, LOOK, own};
use crate::test::settle;
use crate::{Change, Controller, Facts, Found, Permit, Resources};

/// A resource of the account: a number, which is reserved before it has a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Number {
    value: Option<u8>,
}

type Numbers = BTreeMap<String, u8>;

type Places<T> = BTreeMap<String, BTreeMap<String, T>>;

/// The version of the controller.
const VERSION: &str = "one";

const TOY: Name = Name::from_static("toy");

/// The number that cannot be made again.
const KEPT: &str = "kept";

/// What the account refuses.
const REFUSED: u8 = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    Done,
    Away,
    /// What is asked is done, and the answer is lost.
    Lost,
    /// The controller stops, and nothing is asked.
    StopBefore,
    /// What is asked is done, and the controller stops before the answer.
    StopAfter,
}

/// The account, the log, and how each request to either is answered in turn, then always done.
#[derive(Debug, Default)]
struct Toy {
    wanted: BTreeMap<u64, Places<u8>>,
    /// The names that the declaration of each serial names as lost.
    losing: BTreeMap<u64, Vec<&'static str>>,
    account: RefCell<Places<Found<Number>>>,
    log: RefCell<Vec<Written>>,
    answers: RefCell<Vec<Answer>>,
    writes: Cell<usize>,
    /// What the account is found to hold at each later look.
    drifts: RefCell<Vec<Places<Found<Number>>>>,
}

#[derive(Debug, Clone, PartialEq)]
struct Written {
    key: Key,
    resource: Option<Resource>,
    cause: Option<u64>,
}

#[derive(Debug, Clone)]
enum Step {
    Reserve(String),
    Set(String, u8),
    Delete(String),
}

impl Toy {
    async fn ask<T>(&self, act: impl FnOnce() -> Result<T>) -> Result<T> {
        let answer = self.answers.borrow_mut().pop().unwrap_or(Answer::Done);
        let away = || Err(Error::Retry("away".to_owned()));
        match answer {
            Answer::Done => act(),
            Answer::Away => away(),
            Answer::Lost => {
                drop(act());
                away()
            }
            Answer::StopBefore => std::future::pending().await,
            Answer::StopAfter => {
                drop(act());
                std::future::pending().await
            }
        }
    }

    fn newest(&self) -> BTreeMap<Key, Resource> {
        let mut newest = BTreeMap::new();
        for written in self.log.borrow().iter() {
            match &written.resource {
                Some(resource) => drop(newest.insert(written.key.clone(), resource.clone())),
                None => drop(newest.remove(&written.key)),
            }
        }
        newest
    }

    /// Returns the part of the declaration of `serial`.
    fn part(&self, serial: u64) -> Part {
        let losing = self.losing.get(&serial).into_iter().flatten();
        Part {
            serial,
            losing: losing.map(|name| format!("here/{name}")).collect(),
            any: true,
            ..Part::default()
        }
    }

    /// Runs the controller for the declaration of `serial` until it waits, or stops.
    fn run(&self, serial: u64) {
        let events = Events::new(own(LAPTOP, TOY));
        self.follow(serial, &events);
    }

    fn follow(&self, serial: u64, events: &Events) {
        let parts = stream::iter([Ok::<_, Infallible>(self.part(serial))]);
        let mut following = Following::new(self, self, events, VERSION.to_owned());
        let run = following.follow(parts.chain(stream::pending()));
        assert!(run.now_or_never().is_none(), "a controller never ends");
    }

    /// Runs the controller for the declaration of `serial`, again each time it stops, until every
    /// answer is given.
    fn converge(&self, serial: u64) {
        while !self.answers.borrow().is_empty() {
            self.run(serial);
        }
        self.run(serial);
    }
}

impl World for Toy {
    async fn read(&self, controller: &Key) -> Result<Vec<(Position, Resource)>> {
        assert_eq!((&controller.host, &controller.controller), (&LAPTOP, &TOY));
        let read = || {
            let newest = self.newest().into_iter();
            Ok(newest.map(|(key, resource)| {
                let place = self
                    .log
                    .borrow()
                    .iter()
                    .rposition(|written| written.key == key);
                let place = place.expect("an event") as u64 + 1;
                (Position::from(place), resource)
            }))
        };
        Ok(self.ask(read).await?.collect())
    }

    async fn append(
        &self,
        key: &Key,
        resource: Option<&Resource>,
        cause: Option<Position>,
    ) -> Result<Position> {
        let written = Written {
            key: key.clone(),
            resource: resource.cloned(),
            cause: cause.map(u64::from),
        };
        let append = || {
            self.log.borrow_mut().push(written);
            Ok(Position::from(self.log.borrow().len() as u64))
        };
        self.ask(append).await
    }

    async fn replaced(&self, _: &Key, _: Option<Position>) {
        std::future::pending().await
    }

    /// Ends every wait at once but the one for a next look, which comes with the next drift.
    async fn sleep(&self, time: Duration) {
        if time < LOOK {
            return;
        }
        let drift = self.drifts.borrow_mut().pop();
        match drift {
            Some(drift) => drop(self.account.replace(drift)),
            None => std::future::pending().await,
        }
    }
}

impl Controller for Toy {
    type Place = String;
    type Wanted = Numbers;
    type State = Number;
    type Step = Step;

    async fn wanted(&self, part: &Part, _: &Facts) -> Result<Places<u8>> {
        Ok(self.wanted[&part.serial].clone())
    }

    async fn open(&self, place: &str) -> Result<String> {
        Ok(place.to_owned())
    }

    async fn find(&self, place: &String, _: &Numbers) -> Result<Resources<Number>> {
        let read = || {
            let account = self.account.borrow();
            let there = account.get(place).into_iter().flatten();
            let found = there.map(|(name, found)| (name.clone(), found.clone()));
            Ok(found.collect())
        };
        self.ask(read).await
    }

    fn plan(wanted: &Numbers, found: &Resources<Number>) -> Vec<Change<Number, Step>> {
        let set = wanted.iter().filter_map(|(name, value)| {
            let set = Step::Set(name.clone(), *value);
            let steps = match found.get(name) {
                Some(found) if found.state.value == Some(*value) => return None,
                Some(_) => vec![set],
                None => vec![Step::Reserve(name.clone()), set],
            };
            let to = Number {
                value: Some(*value),
            };
            Some(Change::to(name, to, steps))
        });
        let unwanted = found.iter().filter(|(name, _)| !wanted.contains_key(*name));
        let deleted = unwanted.map(|(name, _)| {
            let change = Change::delete(name, vec![Step::Delete(name.clone())]);
            match name.as_str() {
                KEPT => change.losing("all that it holds"),
                _ => change,
            }
        });
        set.chain(deleted).collect()
    }

    async fn make(&self, place: &String, step: &Step, _: &Permit) -> Result<()> {
        let act = || {
            let mut account = self.account.borrow_mut();
            let numbers = account.entry(place.to_owned()).or_default();
            let (Step::Reserve(name) | Step::Set(name, _) | Step::Delete(name)) = step;
            let ours = numbers.get(name).is_none_or(|found| found.ours);
            assert!(ours, "`{name}` is not the locket's");
            self.writes.set(self.writes.get() + 1);
            match step {
                Step::Reserve(name) => {
                    let reserved = || Found::ours(Number { value: None });
                    numbers.entry(name.clone()).or_insert_with(reserved);
                }
                Step::Set(_, REFUSED) => {
                    return Err(Error::Reject("the account refuses 9".to_owned()));
                }
                Step::Set(name, value) => {
                    let found = numbers.get_mut(name).expect("a number is reserved first");
                    found.state.value = Some(*value);
                }
                Step::Delete(name) => drop(numbers.remove(name)),
            }
            Ok(())
        };
        self.ask(act).await
    }
}

fn name() -> impl Strategy<Value = String> {
    prop::sample::select(vec!["one", "two", "three", "four"]).prop_map(str::to_owned)
}

fn place() -> impl Strategy<Value = String> {
    prop::sample::select(vec!["here", "there"]).prop_map(str::to_owned)
}

/// What a declaration wants: some of it nothing, and some of it refused.
fn wanted() -> impl Strategy<Value = Places<u8>> {
    btree_map(place(), btree_map(name(), 0..=REFUSED, 0..4), 0..=2)
}

/// An account in any state, with resources that are not the locket's.
fn account() -> impl Strategy<Value = Places<Found<Number>>> {
    let number = (prop::option::of(0..REFUSED), prop::bool::weighted(0.7));
    let number = number.prop_map(|(value, ours)| Found {
        state: Number { value },
        ours,
    });
    btree_map(place(), btree_map(name(), number, 0..4), 0..=2)
}

fn answers() -> impl Strategy<Value = Vec<Answer>> {
    let answer = prop_oneof![
        4 => Just(Answer::Done),
        1 => Just(Answer::Away),
        1 => Just(Answer::Lost),
        1 => Just(Answer::StopBefore),
        1 => Just(Answer::StopAfter),
    ];
    vec(answer, 0..60)
}

/// Checks `toy`'s account and log after the declaration of `serial`, where the account held
/// `before`: what is not the locket's is as it was; what is wanted exists, with its value unless
/// that is refused; the locket has nothing else in the places it knows; and the log says all of it.
fn check(toy: &Toy, serial: u64, before: &Places<Found<Number>>) -> Result<(), TestCaseError> {
    let account = toy.account.borrow();
    let wanted = &toy.wanted[&serial];
    for (place, numbers) in before {
        for (name, found) in numbers.iter().filter(|(_, found)| !found.ours) {
            prop_assert_eq!(
                account[place].get(name),
                Some(found),
                "{} was changed",
                name
            );
        }
    }
    for (place, numbers) in wanted {
        let nothing = BTreeMap::new();
        let found = account.get(place).unwrap_or(&nothing);
        for (name, value) in numbers {
            let found = &found.get(name).expect("a wanted resource exists");
            if found.ours && *value != REFUSED {
                prop_assert_eq!(found.state.value, Some(*value));
            }
        }
        for (name, found) in found {
            let kept = !found.ours || numbers.contains_key(name);
            prop_assert!(kept, "{} is left", name);
        }
    }
    let newest = toy.newest();
    for (key, resource) in &newest {
        let Some(at) = &key.resource else {
            let refused = newest.values().any(|resource| {
                resource.key.resource.is_some() && matches!(resource.stage, Stage::Refused { .. })
            });
            prop_assert_eq!(matches!(resource.stage, Stage::Refused { .. }), refused);
            prop_assert!(
                refused || resource.stage == Stage::Settled,
                "{:?}",
                resource
            );
            prop_assert_eq!(resource.serial, serial);
            continue;
        };
        let found = account
            .get(&at.place)
            .and_then(|numbers| numbers.get(&at.name));
        prop_assert!(wanted.contains_key(&at.place), "{} is nobody's", key);
        let found = found.map(|found| serde_json::to_string(&found.state).expect("JSON"));
        prop_assert_eq!(&resource.found, &found, "{}", key);
        let left = matches!(resource.stage, Stage::Settled | Stage::Refused { .. });
        prop_assert!(left, "{:?} is left to make", resource);
    }
    let resources = wanted
        .keys()
        .filter_map(|place| Some((place, account.get(place)?)));
    for (place, numbers) in resources {
        for name in numbers.keys() {
            let logged = newest.keys().filter_map(|key| key.resource.as_ref());
            let mut logged = logged.filter(|at| at.place == *place && at.name == *name);
            prop_assert!(logged.next().is_some(), "{} is not in the log", name);
        }
    }
    Ok(())
}

proptest! {
    #[test]
    fn a_controller_that_fails_or_stops_anywhere_makes_what_is_wanted_once_and_nothing_else(
        first in wanted(),
        second in wanted(),
        account in account(),
        failures in [answers(), answers()],
    ) {
        let toy = Toy {
            wanted: [(2, first), (3, second)].into(),
            account: RefCell::new(account),
            ..Toy::default()
        };
        for (serial, failures) in (2..).zip(failures) {
            let before = toy.account.borrow().clone();
            *toy.answers.borrow_mut() = failures;
            toy.converge(serial);
            check(&toy, serial, &before)?;
            let (writes, events) = (toy.writes.get(), toy.log.borrow().len());
            // What was refused is made once more by a controller that starts again.
            if toy.wanted[&serial].values().flatten().any(|(_, value)| *value == REFUSED) {
                continue;
            }
            toy.run(serial);
            prop_assert_eq!(toy.writes.get(), writes);
            let log = toy.log.borrow();
            let more = log[events..].iter().filter(|written| written.key.resource.is_some());
            prop_assert_eq!(more.count(), 0, "{:?}", &log[events..]);
        }
    }

    #[test]
    fn the_log_has_the_beginning_of_a_change_before_its_end_which_names_it(
        wanted in wanted(),
        account in account(),
    ) {
        let toy = Toy {
            wanted: [(2, wanted)].into(),
            account: RefCell::new(account),
            ..Toy::default()
        };
        toy.run(2);
        let log = toy.log.borrow();
        prop_assert_eq!(&log[0].key.resource, &None);
        for (place, written) in log.iter().enumerate().skip(1) {
            let cause = written.cause.map(|cause| usize::try_from(cause).expect("small") - 1);
            let cause = cause.expect("a cause");
            prop_assert!(cause < place);
            let before = log[1..place].iter().rposition(|before| before.key == written.key);
            let making = before.map(|before| before + 1).filter(|before| {
                let resource = log[*before].resource.as_ref();
                resource.is_some_and(|resource| matches!(resource.stage, Stage::Making { .. }))
            });
            prop_assert_eq!(cause, making.unwrap_or(0), "{:?}", written);
        }
    }
}

#[test]
fn a_change_that_is_refused_is_made_once_until_the_resource_is_found_otherwise() {
    let wanted: Numbers = [("one".to_owned(), REFUSED)].into();
    let writes = |drifts: Vec<Places<Found<Number>>>| {
        let toy = Toy {
            wanted: [(2, [("here".to_owned(), wanted.clone())].into())].into(),
            drifts: RefCell::new(drifts),
            ..Toy::default()
        };
        toy.run(2);
        toy.writes.get()
    };
    let reserved = [("one".to_owned(), Found::ours(Number { value: None }))];
    let same = Places::from([("here".to_owned(), reserved.into())]);
    assert_eq!(writes(vec![]), 2, "it is reserved, and refused");
    assert_eq!(writes(vec![same]), 2);
    assert_eq!(writes(vec![Places::new()]), 4);
}

/// A resource that is never found as it is made: a number that is one more at each look.
#[derive(Debug, Default)]
struct Counter(Cell<u32>);

impl Controller for Counter {
    type Place = ();
    type Wanted = ();
    type State = u32;
    type Step = ();

    async fn wanted(&self, _: &Part, _: &Facts) -> Result<BTreeMap<String, ()>> {
        Ok(BTreeMap::new())
    }

    async fn open(&self, _: &str) -> Result<()> {
        Ok(())
    }

    async fn find(&self, (): &(), (): &()) -> Result<Resources<u32>> {
        self.0.update(|found| found + 1);
        Ok([("count".to_owned(), Found::ours(self.0.get()))].into())
    }

    fn plan((): &(), _: &Resources<u32>) -> Vec<Change<u32, ()>> {
        vec![Change::to("count", 0, vec![()])]
    }

    async fn make(&self, (): &(), (): &(), _: &Permit) -> Result<()> {
        Ok(())
    }
}

#[test]
fn a_change_that_is_found_otherwise_each_time_fails_and_waits() {
    let counter = Counter::default();
    let left = settle(&counter, &(), &(), &[]);
    assert!(matches!(left.resources["count"], Stage::Failing { .. }));
    assert!(matches!(left.controller, Stage::Failing { .. }));
    assert_eq!(counter.0.get(), 2);
}

#[test]
fn a_place_that_is_taken_out_stays_as_it_is_and_nothing_is_made_twice_once_it_is_back() {
    let both: Numbers = [("one".to_owned(), 1), ("two".to_owned(), 2)].into();
    let one: Numbers = [("one".to_owned(), 1)].into();
    let with = |numbers: &Numbers| Places::from([("here".to_owned(), numbers.clone())]);
    let toy = Toy {
        wanted: [
            (2, with(&both)),
            (3, Places::new()),
            (4, with(&both)),
            (5, Places::new()),
            (6, with(&one)),
        ]
        .into(),
        ..Toy::default()
    };
    let logged = || {
        let newest = toy.newest().into_iter();
        let logged =
            newest.filter_map(|(key, resource)| Some((key.resource?.name, resource.stage)));
        logged.collect::<Vec<_>>()
    };
    let settled = ["one", "two"].map(|name| (name.to_owned(), Stage::Settled));
    toy.run(2);
    let (account, writes) = (toy.account.borrow().clone(), toy.writes.get());
    for (serial, expected) in [(3, &[][..]), (4, &settled), (5, &[])] {
        toy.run(serial);
        assert_eq!(logged(), expected, "{serial}");
        assert_eq!(*toy.account.borrow(), account, "{serial}");
        assert_eq!(toy.writes.get(), writes, "{serial}");
    }
    toy.run(6);
    assert!(!toy.account.borrow()["here"].contains_key("two"));
    assert_eq!(toy.writes.get(), writes + 1);
}

#[test]
fn what_cannot_be_made_again_goes_only_with_a_declaration_that_names_it() {
    let nothing: Places<u8> = [("here".to_owned(), Numbers::new())].into();
    let kept = Found::ours(Number { value: Some(1) });
    let account = [(KEPT.to_owned(), kept.clone()), ("one".to_owned(), kept)];
    let toy = Toy {
        wanted: [(2, nothing.clone()), (3, nothing.clone()), (4, nothing)].into(),
        losing: [(3, vec!["one"]), (4, vec![KEPT])].into(),
        account: RefCell::new([("here".to_owned(), account.into())].into()),
        ..Toy::default()
    };
    let left = |toy: &Toy| {
        toy.account.borrow()["here"]
            .keys()
            .cloned()
            .collect::<Vec<_>>()
    };
    for serial in [2, 3] {
        toy.run(serial);
        assert_eq!(left(&toy), [KEPT]);
        let newest = toy.newest().into_iter();
        let mut resources = newest.filter(|(key, _)| key.resource.is_some());
        let (_, resource) = resources.next().expect("it is told");
        let Stage::Refused { why, .. } = resource.stage else {
            panic!("{resource:?}");
        };
        assert!(why.ends_with("nobody named that in the deploy"), "{why}");
    }
    toy.run(4);
    assert_eq!(left(&toy), Vec::<String>::new());
}

#[test]
fn a_look_says_why_a_place_is_not_read() {
    let one: Numbers = [("one".to_owned(), 1)].into();
    let toy = Toy {
        wanted: [(2, [("here".to_owned(), one)].into())].into(),
        answers: RefCell::new(vec![Answer::Away]),
        ..Toy::default()
    };
    let events = Events::new(own(LAPTOP, TOY));
    let following = Following::new(&toy, &toy, &events, VERSION.to_owned());
    let plan = following.look(&toy.part(2)).now_or_never();
    let plan = plan.expect("a look ends");
    assert_eq!(plan.resources, []);
    assert_eq!(plan.lacks, Some(Error::Retry("here: away".to_owned())));
}

#[test]
fn a_part_that_is_written_for_another_version_is_not_read() {
    let one: Numbers = [("one".to_owned(), 1)].into();
    let toy = Toy {
        wanted: [(2, [("here".to_owned(), one)].into())].into(),
        ..Toy::default()
    };
    let part = |version: &str| Part {
        version: Some(version.to_owned()),
        any: false,
        ..toy.part(2)
    };
    let events = Events::new(own(LAPTOP, TOY));
    let following = Following::new(&toy, &toy, &events, VERSION.to_owned());
    let look = |version| {
        let plan = following.look(&part(version)).now_or_never();
        plan.expect("a look ends")
    };
    assert_eq!(look(VERSION).resources.len(), 1);
    for other in ["two", ""] {
        let plan = look(other);
        assert_eq!(plan.resources, []);
        assert!(matches!(plan.lacks, Some(Error::Retry(_))), "{plan:?}");
    }
}

#[test]
fn a_look_says_what_became_of_the_same_change_before() {
    let refused = Places::from([(
        "here".to_owned(),
        Numbers::from([("one".to_owned(), REFUSED)]),
    )]);
    let toy = Toy {
        wanted: [(2, refused.clone()), (3, refused)].into(),
        ..Toy::default()
    };
    let events = Events::new(own(LAPTOP, TOY));
    toy.follow(2, &events);
    let look = |serial| {
        let following = Following::new(&toy, &toy, &events, VERSION.to_owned());
        let plan = following.look(&toy.part(serial)).now_or_never();
        let mut resources = plan.expect("a look ends").resources;
        resources.pop().expect("the number").stage
    };
    let says = "the account refuses 9";
    assert!(matches!(look(2), Stage::Refused { why, .. } if why == says));
    assert!(matches!(look(3), Stage::Failing { why, .. } if why == says));
}

#[test]
fn a_change_that_the_log_missed_is_sent_and_a_refusal_that_is_over_is_not() {
    let (toy, events) = (Toy::default(), Events::new(own(LAPTOP, TOY)));
    let change = resource::Change::default;
    let refused = Stage::Refused {
        change: change(),
        why: "no".to_owned(),
    };
    for stage in [Stage::Making { change: change() }, refused, Stage::Settled] {
        let own = Resource {
            key: own(LAPTOP, TOY),
            serial: 2,
            found: None,
            ours: true,
            stage,
        };
        events.record(own, None);
    }
    assert!(events.send(&toy).now_or_never().is_none());
    let log = toy.log.borrow();
    let stages = log
        .iter()
        .filter_map(|written| Some(written.resource.as_ref()?.stage.clone()));
    let expected = [Stage::Making { change: change() }, Stage::Settled];
    assert_eq!(stages.collect::<Vec<_>>(), expected);
}
