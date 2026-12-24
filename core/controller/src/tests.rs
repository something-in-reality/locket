//! The laws of [`run`](crate::run), of a controller of numbers in a world that fails, loses answers
//! and stops at any point.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use futures::{FutureExt as _, StreamExt as _, stream};
use locket::Declared;
use locket::schema::database::Position;
use locket::schema::declaration::{Declaration, Envelope};
use locket::schema::resource::{At, Key, Resource, SILENT, Stage};
use locket::schema::test::{LAPTOP, LOCKET, root};
use locket::schema::{Error, Name, Result};
use proptest::collection::{btree_map, vec};
use proptest::prelude::*;
use serde::Serialize;

use crate::journal::World;
use crate::run::{Following, LOOK, follow};
use crate::{Change, Controller, Found, Permit, Resources, Whose};

/// A resource of the account: a number, which is reserved before it has a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Number {
    value: Option<u8>,
}

type Numbers = BTreeMap<String, u8>;

type Places<T> = BTreeMap<String, BTreeMap<String, T>>;

/// The place whose resources carry no mark.
const UNMARKED: &str = "there";

/// The number that cannot be made again.
const KEPT: &str = "kept";

/// What goes on of the number `one` that is left.
const COUNTS: &str = "keeps counting";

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
    /// Each place and name that a declaration has wanted.
    ever: RefCell<Vec<(String, String)>>,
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

    fn declared(&self, serial: u64) -> Declared {
        let losing = self.losing.get(&serial).into_iter().flatten();
        let losing = losing.map(|name| Key {
            host: LAPTOP,
            controller: Toy::NAME,
            resource: Some(At {
                place: "here".to_owned(),
                name: (*name).to_owned(),
            }),
        });
        let declaration = Declaration {
            serial,
            losing: losing.collect(),
            ..Declaration::default()
        };
        Declared {
            envelope: Envelope::seal(&declaration, &root(0).child(&LOCKET)).envelope,
            declaration: Arc::new(declaration),
        }
    }

    /// Runs the controller for the declaration of `serial` until it waits, or stops.
    fn run(&self, serial: u64) {
        let wanted = &self.wanted[&serial];
        // A place that is left takes with it who made what carries no mark.
        self.ever
            .borrow_mut()
            .retain(|(place, _)| wanted.contains_key(place));
        for (place, numbers) in wanted {
            let names = numbers.keys().map(|name| (place.clone(), name.clone()));
            self.ever.borrow_mut().extend(names);
        }
        let declared = stream::iter([Ok::<_, Infallible>(Arc::new(self.declared(serial)))]);
        let run = follow(self, self, declared.chain(stream::pending()), LAPTOP);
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
        assert_eq!(
            (&controller.host, &controller.controller),
            (&LAPTOP, &Toy::NAME)
        );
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

    /// Ends every wait at once but the one for the next look.
    async fn sleep(&self, time: Duration) {
        if time >= LOOK {
            std::future::pending().await
        }
    }
}

impl Controller for Toy {
    const NAME: Name = Name::from_static("toy");

    type Wanted = Numbers;
    type State = Number;
    type Step = Step;

    async fn wanted(&self, declared: &Declared) -> Result<Places<u8>> {
        Ok(self.wanted[&declared.envelope.serial].clone())
    }

    /// Finds each number, with what the account alone knows of it as its output.
    async fn find(
        &self,
        place: &str,
        _: &Numbers,
        _: &BTreeSet<String>,
    ) -> Result<Resources<Number>> {
        let read = || {
            let account = self.account.borrow();
            let there = account.get(place).into_iter().flatten();
            let found = there.map(|(name, found)| {
                let address = format!("{place}/{name}");
                (name.clone(), found.clone().output("address", address))
            });
            Ok(found.collect())
        };
        self.ask(read).await
    }

    fn plan(wanted: &Numbers, found: &Resources<Number>) -> Vec<Change<Step>> {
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
            Some(Change::to(name, &to, steps))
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

    fn remains(name: &str) -> Option<&'static str> {
        (name == "one").then_some(COUNTS)
    }

    async fn make(&self, place: &str, step: &Step, _: &Permit) -> Result<()> {
        let act = || {
            let mut account = self.account.borrow_mut();
            let numbers = account.entry(place.to_owned()).or_default();
            let (Step::Reserve(name) | Step::Set(name, _) | Step::Delete(name)) = step;
            let ever = (place.to_owned(), name.clone());
            let ours = numbers.get(name).is_none_or(|found| match found.whose {
                Whose::Ours => true,
                Whose::Theirs => false,
                Whose::Unmarked => self.ever.borrow().contains(&ever),
            });
            assert!(ours, "`{name}` is not the locket's");
            self.writes.set(self.writes.get() + 1);
            match step {
                Step::Reserve(name) => {
                    let marks = place != UNMARKED;
                    let made = if marks { Found::ours } else { Found::unmarked };
                    let reserved = || made(Number { value: None });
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
    let number = number.prop_map(|(value, ours)| {
        let made = if ours { Found::ours } else { Found::theirs };
        made(Number { value })
    });
    let places = btree_map(place(), btree_map(name(), number, 0..4), 0..=2);
    places.prop_map(|mut places| {
        let unmarked = places.get_mut(UNMARKED).into_iter().flatten();
        unmarked.for_each(|(_, found)| found.whose = Whose::Unmarked);
        places
    })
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
    let ever = toy.ever.borrow();
    let ours = |place: &String, name: &String, whose| match whose {
        Whose::Ours => true,
        Whose::Theirs => false,
        Whose::Unmarked => ever.contains(&(place.clone(), name.clone())),
    };
    for (place, numbers) in before {
        for (name, found) in numbers
            .iter()
            .filter(|(name, found)| !ours(place, name, found.whose))
        {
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
            if found.whose != Whose::Theirs && *value != REFUSED {
                prop_assert_eq!(found.state.value, Some(*value));
            }
        }
        for (name, found) in found {
            let kept = !ours(place, name, found.whose) || numbers.contains_key(name);
            prop_assert!(kept, "{} is left", name);
        }
    }
    let newest = toy.newest();
    for (key, resource) in &newest {
        let Some(at) = &key.resource else {
            let refused = newest.values().any(|resource| {
                resource.key.resource.is_some() && matches!(resource.stage, Stage::Refused(..))
            });
            prop_assert_eq!(matches!(resource.stage, Stage::Refused(..)), refused);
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
        if let Stage::Left(remains) = &resource.stage {
            prop_assert_eq!(remains.as_deref(), Toy::remains(&at.name));
            prop_assert!(!wanted.contains_key(&at.place), "{} is looked after", key);
            continue;
        }
        prop_assert!(wanted.contains_key(&at.place), "{} is not left", key);
        let found = found.map(|found| serde_json::to_string(&found.state).expect("JSON"));
        prop_assert_eq!(&resource.found, &found, "{}", key);
        let address = found.map(|_| format!("{}/{}", at.place, at.name));
        prop_assert_eq!(resource.outputs.get("address"), address.as_ref(), "{}", key);
        let left = matches!(resource.stage, Stage::Settled | Stage::Refused(..));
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
            toy.run(serial);
            prop_assert_eq!(toy.writes.get(), writes);
            let log = toy.log.borrow();
            let more = log[events..].iter().filter(|written| written.key.resource.is_some());
            prop_assert_eq!(more.count(), 0, "{:?}", &log[events..]);
        }
    }

    #[test]
    fn a_change_is_published_before_it_is_made_and_its_end_names_it(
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
                resource.is_some_and(|resource| matches!(resource.stage, Stage::Making(_)))
            });
            prop_assert_eq!(cause, making.unwrap_or(0), "{:?}", written);
        }
    }
}

#[test]
fn a_change_that_is_refused_is_made_once_until_the_resource_is_found_otherwise() {
    let wanted: Numbers = [("one".to_owned(), REFUSED)].into();
    let toy = Toy {
        wanted: [(2, [("here".to_owned(), wanted)].into())].into(),
        ..Toy::default()
    };
    toy.run(2);
    toy.run(2);
    assert_eq!(toy.writes.get(), 2, "it is reserved, and refused");
    toy.account.borrow_mut().clear();
    toy.run(2);
    assert_eq!(toy.writes.get(), 4);
}

#[test]
fn a_place_that_is_taken_out_is_left_as_it_is_and_nothing_is_made_twice_once_it_is_back() {
    for place in ["here", UNMARKED] {
        let both: Numbers = [("one".to_owned(), 1), ("two".to_owned(), 2)].into();
        let one: Numbers = [("one".to_owned(), 1)].into();
        let out = Places::new;
        let with = |numbers: &Numbers| Places::from([(place.to_owned(), numbers.clone())]);
        let toy = Toy {
            wanted: [with(&both), out(), with(&both), out(), with(&one)]
                .into_iter()
                .zip(2..)
                .map(|(wanted, serial)| (serial, wanted))
                .collect(),
            ..Toy::default()
        };
        let stages = || {
            let newest = toy.newest().into_iter();
            let stages =
                newest.filter_map(|(key, resource)| Some((key.resource?.name, resource.stage)));
            stages.collect::<Vec<_>>()
        };
        let all = |[one, two]: [Stage; 2]| vec![("one".to_owned(), one), ("two".to_owned(), two)];
        toy.run(2);
        let (account, writes) = (toy.account.borrow().clone(), toy.writes.get());
        let left = [Stage::Left(Some(COUNTS.to_owned())), Stage::Left(None)];
        for (serial, stages_after) in [
            (3, left.clone()),
            (4, [Stage::Settled, Stage::Settled]),
            (5, left),
        ] {
            toy.run(serial);
            assert_eq!(stages(), all(stages_after), "{serial}");
            assert_eq!(*toy.account.borrow(), account, "{serial}");
            assert_eq!(toy.writes.get(), writes, "{serial}");
        }
        // Only a mark still says whose the other is.
        toy.run(6);
        let marked = place != UNMARKED;
        assert_eq!(!toy.account.borrow()[place].contains_key("two"), marked);
        assert_eq!(toy.writes.get(), writes + usize::from(marked));
    }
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
        let Stage::Refused(_, why) = resource.stage else {
            panic!("{resource:?}");
        };
        assert!(why.ends_with("nobody named that in the deploy"), "{why}");
    }
    toy.run(4);
    assert_eq!(left(&toy), Vec::<String>::new());
}

#[test]
fn a_look_says_why_a_place_is_not_read_and_only_then_that_the_database_is_silent() {
    use Answer::{Away, Done};
    let one: Numbers = [("one".to_owned(), 1)].into();
    // How the database answers, and then the place.
    for (answers, expected) in [
        ([Done, Away], "here: away"),
        ([Away, Away], "here: away"),
        ([Away, Done], SILENT),
    ] {
        let toy = Toy {
            wanted: [(2, [("here".to_owned(), one.clone())].into())].into(),
            answers: RefCell::new(answers.into_iter().rev().collect()),
            ..Toy::default()
        };
        let declared = toy.declared(2);
        let mut following = Following::new(&toy, &toy, LAPTOP);
        let resources = following.look(&declared).now_or_never();
        let resources = resources.expect("a look ends");
        let own = resources
            .iter()
            .find(|resource| resource.key.resource.is_none());
        let Some(Stage::Failing(_, why)) = own.map(|own| &own.stage) else {
            panic!("{resources:?}");
        };
        assert_eq!(why, expected);
    }
}
