//! The laws of [`run`](crate::run), of a controller of numbers in a world that fails, loses answers
//! and stops at any point.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use futures::{FutureExt as _, StreamExt as _, stream};
use locket::Declared;
use locket::schema::database::Position;
use locket::schema::declaration::{Declaration, Envelope};
use locket::schema::test::{LAPTOP, LOCKET, declaration, root};
use locket::schema::thing::{Key, Stage, Thing};
use locket::schema::{Error, Name, Result};
use proptest::collection::{btree_map, vec};
use proptest::prelude::*;
use serde::Serialize;
use serde_json::json;

use crate::journal::{Journal, World};
use crate::run::{Following, LOOK, SILENT, follow};
use crate::{Change, Controller, Found, Permit, Things, Whose};

/// A thing of the account: a number, which is reserved before it has a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Number {
    value: Option<u8>,
}

/// What is wanted of a place: numbers, by name.
type Numbers = BTreeMap<String, u8>;

/// Each place, and the numbers there.
type Places<T> = BTreeMap<String, BTreeMap<String, T>>;

/// The place whose things carry no mark.
const UNMARKED: &str = "there";

/// The value that the account refuses.
const REFUSED: u8 = 9;

/// How the account or the database answers a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    /// It does what is asked.
    Done,
    /// It is away, and does nothing.
    Away,
    /// It does what is asked, and the answer is lost.
    Lost,
    /// The controller stops before it is asked.
    StopBefore,
    /// It does what is asked, and the controller stops before the answer.
    StopAfter,
}

/// The account, the log, and how each request to either is answered in turn, then always done.
#[derive(Debug, Default)]
struct Toy {
    wanted: BTreeMap<u64, Places<u8>>,
    account: RefCell<Places<Found<Number>>>,
    log: RefCell<Vec<Written>>,
    answers: RefCell<Vec<Answer>>,
    writes: Cell<usize>,
    /// Each place and name that a declaration has wanted.
    ever: RefCell<Vec<(String, String)>>,
    /// The event that empties the account once the controller waits.
    emptied: Cell<Option<Position>>,
    /// How many of the log's first events another database has, which takes its place once the
    /// controller waits.
    restored: Cell<Option<usize>>,
    /// How many of the next requests the database does not answer. The account is emptied at the first wait
    /// meanwhile.
    silent: Cell<usize>,
    /// How many of the next reads a place refuses.
    unreadable: Cell<usize>,
}

/// An event of the log.
#[derive(Debug, Clone, PartialEq)]
struct Written {
    key: Key,
    thing: Option<Thing>,
    cause: Option<u64>,
}

#[derive(Debug, Clone)]
enum Step {
    Reserve(String),
    Set(String, u8),
    Delete(String),
}

impl Toy {
    /// Answers a request that `act` performs.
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

    /// Returns the newest event of each key.
    fn newest(&self) -> BTreeMap<Key, Thing> {
        let mut newest = BTreeMap::new();
        for written in self.log.borrow().iter() {
            match &written.thing {
                Some(thing) => drop(newest.insert(written.key.clone(), thing.clone())),
                None => drop(newest.remove(&written.key)),
            }
        }
        newest
    }

    /// Returns the declaration of `serial`, as a controller follows it.
    fn declared(serial: u64) -> Declared {
        let declaration = Declaration {
            serial,
            ..declaration()
        };
        Declared {
            envelope: Envelope::seal(&declaration, &root(0).child(&LOCKET)).envelope,
            declaration: Arc::new(declaration),
        }
    }

    /// Runs the controller for the declaration of `serial` until it waits, or stops.
    fn run(&self, serial: u64) {
        self.run_as(self, serial);
    }

    /// Runs `controller`, whose world this is, as [`Toy::run`] does.
    fn run_as(&self, controller: &impl Controller, serial: u64) {
        for (place, numbers) in &self.wanted[&serial] {
            let names = numbers.keys().map(|name| (place.clone(), name.clone()));
            self.ever.borrow_mut().extend(names);
        }
        let declared = stream::iter([Ok::<_, Infallible>(Arc::new(Toy::declared(serial)))]);
        let declared = declared.chain(stream::pending());
        let run = follow(controller, self, declared, LAPTOP);
        assert!(run.now_or_never().is_none(), "a controller never ends");
    }

    /// Returns what the controller answers for the declaration of `serial`, which it has not run
    /// for.
    fn look(&self, serial: u64) -> Vec<Thing> {
        let declared = Toy::declared(serial);
        let mut following = Following::new(self, self, LAPTOP);
        let looked = following.look(&declared).now_or_never();
        looked.expect("a look waits for nothing")
    }

    /// Returns whether the database answers the next request.
    fn answers(&self) -> Result<()> {
        match self.silent.get() {
            0 => Ok(()),
            left => {
                self.silent.set(left - 1);
                Err(Error::Retry("silent".to_owned()))
            }
        }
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
    async fn read(&self, controller: &Key) -> Result<Vec<(Position, Thing)>> {
        assert_eq!(
            (&controller.host, &controller.controller),
            (&LAPTOP, &Toy::NAME)
        );
        self.answers()?;
        let read = || {
            let newest = self.newest().into_iter();
            Ok(newest.map(|(key, thing)| {
                let place = self
                    .log
                    .borrow()
                    .iter()
                    .rposition(|written| written.key == key);
                let place = place.expect("an event") as u64 + 1;
                (Position::from(place), thing)
            }))
        };
        Ok(self.ask(read).await?.collect())
    }

    async fn append(
        &self,
        key: &Key,
        thing: Option<&Thing>,
        cause: Option<Position>,
    ) -> Result<Position> {
        self.answers()?;
        let written = Written {
            key: key.clone(),
            thing: thing.cloned(),
            cause: cause.map(u64::from),
        };
        let append = || {
            self.log.borrow_mut().push(written);
            Ok(Position::from(self.log.borrow().len() as u64))
        };
        self.ask(append).await
    }

    async fn replaced(&self, key: &Key, sent: Option<Position>) {
        if let Some(events) = self.restored.take() {
            self.log.borrow_mut().truncate(events);
            return;
        }
        let newest = (self.log.borrow().iter()).rposition(|written| written.key == *key);
        if newest.map(|place| Position::from(place as u64 + 1)) == sent {
            std::future::pending().await
        }
    }

    /// Ends every wait at once but the one for the next look.
    async fn sleep(&self, time: Duration) {
        if time >= LOOK || time == Duration::from_secs(10) {
            std::future::pending().await
        }
        if self.silent.get() > 0 {
            self.account.borrow_mut().clear();
        }
    }
}

impl Controller for Toy {
    const NAME: Name = Name::from_static("toy");

    type Wanted = Numbers;
    type State = Number;
    type Step = Step;

    /// Does not know what an unknown declaration wants, as where another controller is to say
    /// something first.
    async fn wanted(&self, declared: &Declared) -> Result<Places<u8>> {
        let wanted = self.wanted.get(&declared.envelope.serial).cloned();
        wanted.ok_or_else(|| Error::Retry("nobody has said it yet".to_owned()))
    }

    /// Finds each number, with what the account alone knows of it as its output.
    async fn find(&self, place: &str, _: &Numbers) -> Result<Things<Number>> {
        if let Some(left) = self.unreadable.get().checked_sub(1) {
            self.unreadable.set(left);
            return Err(Error::Reject("a command failed".to_owned()));
        }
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

    fn plan(wanted: &Numbers, found: &Things<Number>) -> Vec<Change<Step>> {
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
        let deleted =
            unwanted.map(|(name, _)| Change::delete(name, vec![Step::Delete(name.clone())]));
        set.chain(deleted).collect()
    }

    async fn changed(&self) -> Position {
        match self.emptied.take() {
            Some(event) => {
                self.account.borrow_mut().clear();
                event
            }
            None => std::future::pending().await,
        }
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

/// The controller of numbers as one of its own host, which does not wait for the database, and to which
/// what nothing marks belongs only if it made it.
struct Impatient<'a>(&'a Toy);

impl Controller for Impatient<'_> {
    const NAME: Name = Toy::NAME;
    const WAITS: bool = false;
    const OUTSIDE: bool = false;
    const ADOPTS: bool = false;

    type Wanted = Numbers;
    type State = Number;
    type Step = Step;

    async fn wanted(&self, declared: &Declared) -> Result<Places<u8>> {
        self.0.wanted(declared).await
    }

    async fn find(&self, place: &str, wanted: &Numbers) -> Result<Things<Number>> {
        self.0.find(place, wanted).await
    }

    fn plan(wanted: &Numbers, found: &Things<Number>) -> Vec<Change<Step>> {
        Toy::plan(wanted, found)
    }

    async fn make(&self, place: &str, step: &Step, permit: &Permit) -> Result<()> {
        self.0.make(place, step, permit).await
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

/// An account in any state, with things that are not the locket's.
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

/// Checks `toy`'s account and log after the declaration of `serial`, where the account held `before`:
/// what is not the locket's is as it was; what is wanted exists, with its value unless that is
/// refused; the locket has nothing else in the places it knows; and the log says all of it.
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
            let found = &found.get(name).expect("a wanted thing exists");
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
    for (key, thing) in &newest {
        let Some(at) = &key.thing else {
            let refused = newest.values().any(|thing| {
                thing.key.thing.is_some() && matches!(thing.stage, Stage::Refused(..))
            });
            prop_assert_eq!(matches!(thing.stage, Stage::Refused(..)), refused);
            prop_assert!(refused || thing.stage == Stage::Settled, "{:?}", thing);
            prop_assert_eq!(thing.serial, serial);
            continue;
        };
        let found = account
            .get(&at.place)
            .and_then(|numbers| numbers.get(&at.name));
        let found = found.map(|found| serde_json::to_string(&found.state).expect("JSON"));
        prop_assert_eq!(&thing.found, &found, "{}", key);
        let address = found.map(|_| format!("{}/{}", at.place, at.name));
        prop_assert_eq!(thing.outputs.get("address"), address.as_ref(), "{}", key);
        let left = matches!(thing.stage, Stage::Settled | Stage::Refused(..));
        prop_assert!(left, "{:?} is left to make", thing);
    }
    let things = wanted
        .keys()
        .filter_map(|place| Some((place, account.get(place)?)));
    for (place, numbers) in things {
        for name in numbers.keys() {
            let logged = newest.keys().filter_map(|key| key.thing.as_ref());
            let mut logged = logged.filter(|at| at.place == *place && at.name == *name);
            prop_assert!(logged.next().is_some(), "{} is not in the log", name);
        }
    }
    Ok(())
}

proptest! {
    #[test]
    fn a_controller_that_fails_or_stops_anywhere_makes_what_is_wanted_and_nothing_else(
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
        }
    }

    #[test]
    fn a_second_run_changes_and_publishes_nothing(wanted in wanted(), account in account()) {
        let toy = Toy {
            wanted: [(2, wanted)].into(),
            account: RefCell::new(account),
            ..Toy::default()
        };
        toy.run(2);
        let (writes, log) = (toy.writes.get(), toy.log.borrow().clone());
        toy.run(2);
        prop_assert_eq!(toy.writes.get(), writes);
        // The controller says that it looks, and that nothing is left.
        let more = toy.log.borrow()[log.len()..].to_vec();
        prop_assert!(more.iter().all(|written| written.key.thing.is_none()), "{:?}", more);
    }

    #[test]
    fn what_a_database_restored_from_an_older_copy_lacks_is_said_again_and_nothing_is_made_again(
        first in wanted(),
        second in wanted(),
        account in account(),
        events in 0..60_usize,
    ) {
        let calm = Toy {
            wanted: [(2, first), (3, second)].into(),
            account: RefCell::new(account),
            ..Toy::default()
        };
        calm.run(2);
        let restored = Toy {
            wanted: calm.wanted.clone(),
            account: calm.account.clone(),
            log: calm.log.clone(),
            writes: calm.writes.clone(),
            ever: calm.ever.clone(),
            restored: Cell::new(Some(events)),
            ..Toy::default()
        };
        calm.run(3);
        restored.run(3);
        prop_assert_eq!(restored.restored.get(), None);
        prop_assert_eq!(restored.newest(), calm.newest());
        prop_assert_eq!(restored.writes.get(), calm.writes.get());
        prop_assert_eq!(&restored.account, &calm.account);
    }

    #[test]
    fn a_look_returns_what_the_run_then_makes_and_makes_and_publishes_nothing(
        first in wanted(),
        second in wanted(),
        account in account(),
    ) {
        let toy = Toy {
            wanted: [(2, first), (3, second)].into(),
            account: RefCell::new(account),
            ..Toy::default()
        };
        toy.run(2);
        let before = (toy.writes.get(), toy.log.borrow().clone(), toy.account.borrow().clone());
        let looked = toy.look(3);
        let after = (toy.writes.get(), toy.log.borrow().clone(), toy.account.borrow().clone());
        prop_assert_eq!(&after, &before);
        toy.run(3);
        let mut run = toy.log.borrow()[before.1.len()..].to_vec();
        run.retain(|written| written.key.thing.is_some());
        // What the run first says of a thing is what the look said, but that a thing is as it was.
        for thing in &looked {
            let first = run.iter().find(|written| written.key == thing.key);
            match first {
                Some(first) => prop_assert_eq!(first.thing.as_ref(), Some(thing)),
                None => prop_assert_eq!(&thing.stage, &Stage::Settled),
            }
        }
        let known = |written: &Written| looked.iter().any(|thing| thing.key == written.key);
        prop_assert!(run.iter().all(|written| known(written) || written.thing.is_none()), "{:?}", run);
        // Once all is made, only what is refused is left to do.
        let left = toy.look(3).into_iter().filter(|thing| thing.stage != Stage::Settled);
        let refused = |thing: &Thing| match &thing.stage {
            Stage::Refused(_, why) => why == crate::THEIRS,
            Stage::Making(change) => change.to == Some(json!({ "value": REFUSED }).to_string()),
            _ => false,
        };
        let left: Vec<Thing> = left.collect();
        prop_assert!(left.iter().all(refused), "{:?}", left);
    }

    #[test]
    fn a_plan_of_what_was_just_made_is_empty(wanted in btree_map(name(), 0..REFUSED, 0..4)) {
        let toy = Toy {
            wanted: [(2, [("here".to_owned(), wanted.clone())].into())].into(),
            ..Toy::default()
        };
        toy.run(2);
        let account = toy.account.borrow();
        let found = account.get("here").cloned().unwrap_or_default();
        prop_assert!(Toy::plan(&wanted, &found).is_empty());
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
        prop_assert_eq!(&log[0].key.thing, &None);
        for (place, written) in log.iter().enumerate().skip(1) {
            let cause = written.cause.map(|cause| usize::try_from(cause).expect("small") - 1);
            let cause = cause.expect("a cause");
            prop_assert!(cause < place);
            let before = log[1..place].iter().rposition(|before| before.key == written.key);
            let making = before.map(|before| before + 1).filter(|before| {
                let thing = log[*before].thing.as_ref();
                thing.is_some_and(|thing| matches!(thing.stage, Stage::Making(_)))
            });
            prop_assert_eq!(cause, making.unwrap_or(0), "{:?}", written);
        }
    }
}

/// Returns a toy that wants `wanted` of the place `here`, for serials 1 to 3.
fn toy(wanted: &[(&str, u8)]) -> Toy {
    let wanted: Numbers = wanted
        .iter()
        .map(|(name, value)| ((*name).to_owned(), *value))
        .collect();
    let places: Places<u8> = [("here".to_owned(), wanted)].into();
    Toy {
        wanted: [1, 2, 3].map(|serial| (serial, places.clone())).into(),
        ..Toy::default()
    }
}

#[test]
fn a_refused_change_is_made_again_only_for_a_newer_declaration() {
    let toy = toy(&[("one", REFUSED), ("two", 2)]);
    toy.run(2);
    let writes = toy.writes.get();
    toy.run(2);
    assert_eq!(toy.writes.get(), writes);
    toy.run(3);
    assert_eq!(toy.writes.get(), writes + 1);
    let newest = toy.newest();
    let own = newest
        .values()
        .find(|thing| thing.key.thing.is_none())
        .expect("the controller");
    let why = "one: the account refuses 9".to_owned();
    assert!(
        matches!(&own.stage, Stage::Refused(_, refused) if *refused == why),
        "{own:?}"
    );
}

// Its first step changes what is found, which is no reason to make the rest again.
#[test]
fn a_change_that_is_refused_after_its_first_step_is_made_once() {
    let toy = toy(&[("one", REFUSED)]);
    toy.run(2);
    assert_eq!(toy.writes.get(), 2);
}

#[test]
fn a_controller_that_does_not_wait_for_the_database_repairs_what_drifts_while_it_is_away() {
    let toy = toy(&[("one", 1)]);
    // Two of the first pass, at whose end the account is emptied, and the first of the second.
    toy.silent.set(3);
    toy.run_as(&Impatient(&toy), 1);
    assert_eq!(toy.writes.get(), 4);
    let account = toy.account.borrow();
    assert_eq!(account["here"]["one"].state.value, Some(1));
    let newest = toy.newest();
    assert!(newest.values().all(|thing| thing.stage == Stage::Settled));
    assert_eq!(newest.len(), 2);
}

#[test]
fn a_look_deletes_what_is_in_a_place_that_is_no_longer_declared() {
    let mut toy = toy(&[("one", 1)]);
    toy.wanted.insert(3, Places::new());
    toy.run(2);
    let there = Found::theirs(Number { value: Some(2) });
    let mut account = toy.account.take();
    let here = account.get_mut("here").expect("the place");
    here.insert("two".to_owned(), there);
    toy.account.replace(account);
    let looked = toy.look(3);
    let looked: Vec<String> = looked.iter().map(ToString::to_string).collect();
    assert_eq!(looked, [r#"one - {"value":1}"#]);
}

#[test]
fn a_look_says_what_it_does_not_know_and_all_that_it_knows() {
    let toy = toy(&[("one", 1)]);
    toy.run(2);
    let own = |looked: Vec<Thing>| {
        let own = looked.into_iter().find(|thing| thing.key.thing.is_none());
        own.map(|own| own.stage)
    };
    assert_eq!(own(toy.look(3)), None);
    toy.silent.set(1);
    let looked = toy.look(3);
    assert_eq!(looked.len(), 2, "{looked:?}");
    let own_stage = own(looked);
    assert!(
        matches!(&own_stage, Some(Stage::Failing(_, why)) if why == SILENT),
        "{own_stage:?}"
    );
    let own_stage = own(toy.look(4));
    let why = "nobody has said it yet";
    assert!(
        matches!(&own_stage, Some(Stage::Failing(_, unknown)) if unknown == why),
        "{own_stage:?}"
    );
    toy.unreadable.set(1);
    let own_stage = own(toy.look(3));
    let why = "here: a command failed";
    assert!(
        matches!(&own_stage, Some(Stage::Refused(_, refused)) if refused == why),
        "{own_stage:?}"
    );
}

#[test]
fn a_place_that_refuses_once_to_be_read_is_said_to_and_read_again_soon() {
    let toy = toy(&[("one", 1)]);
    toy.unreadable.set(1);
    toy.run(2);
    let account = toy.account.borrow();
    assert_eq!(account["here"]["one"].state.value, Some(1));
    let log = toy.log.borrow();
    let own = log.iter().filter(|written| written.key.thing.is_none());
    let own: Vec<&Stage> = own
        .map(|written| &written.thing.as_ref().expect("the controller").stage)
        .collect();
    let why = "here: a command failed";
    assert!(
        matches!(own[..], [Stage::Making(_), Stage::Refused(_, refused), Stage::Settled] if refused == why),
        "{own:?}"
    );
}

#[test]
fn nothing_changes_from_the_first_declaration_and_the_next_one_changes_it() {
    let toy = toy(&[("changed", 2), ("made", 1)]);
    let there = |value| Found::ours(Number { value: Some(value) });
    let numbers = [
        ("changed".to_owned(), there(1)),
        ("deleted".to_owned(), there(1)),
    ];
    (toy.account.borrow_mut()).insert("here".to_owned(), numbers.into());
    toy.run(1);
    assert_eq!(toy.writes.get(), 0);
    let newest = toy.newest();
    let refused = newest.iter().filter_map(|(key, thing)| {
        let refused =
            matches!(&thing.stage, Stage::Refused(_, why) if why == crate::run::UNDEPLOYED);
        refused.then(|| key.thing.as_ref().map(|at| at.name.as_str()))
    });
    let refused: Vec<_> = refused.flatten().collect();
    assert_eq!(refused, ["changed", "deleted", "made"]);
    toy.run(2);
    let account = toy.account.borrow();
    let values = account["here"].iter();
    let values: Vec<_> = values
        .map(|(name, it)| (name.as_str(), it.state.value))
        .collect();
    assert_eq!(values, [("changed", Some(2)), ("made", Some(1))]);
}

#[test]
fn a_refusal_is_forgotten_once_the_place_is_empty() {
    let toy = toy(&[("one", REFUSED)]);
    toy.run(2);
    let writes = toy.writes.get();
    toy.account.borrow_mut().clear();
    toy.run(2);
    assert!(toy.writes.get() > writes);
}

#[test]
fn what_drifts_is_made_again_and_nothing_caused_it() {
    let toy = toy(&[("one", 1)]);
    toy.run(2);
    let known = toy.log.borrow().len();
    toy.account
        .borrow_mut()
        .get_mut("here")
        .expect("the place")
        .clear();
    // The look after the first pass, which a run begins with.
    toy.run(2);
    let account = toy.account.borrow();
    assert_eq!(account["here"]["one"].state.value, Some(1));
    let log = toy.log.borrow();
    let begun = log[known..]
        .iter()
        .find(|written| written.key.thing.is_some());
    let begun = begun.expect("the change").thing.as_ref().expect("an event");
    assert_eq!(begun.to_string(), r#"one + {"value":1}"#);
}

#[test]
fn what_changes_while_a_controller_waits_is_made_at_once_and_caused_by_the_event() {
    let toy = toy(&[("one", 1)]);
    toy.emptied.set(Some(Position::from(77)));
    toy.run(2);
    let account = toy.account.borrow();
    assert_eq!(account["here"]["one"].state.value, Some(1));
    let log = toy.log.borrow();
    let begun = log.iter().filter(|written| {
        let thing = written.thing.as_ref();
        written.key.thing.is_some()
            && thing.is_some_and(|thing| matches!(thing.stage, Stage::Making(_)))
    });
    let causes: Vec<Option<u64>> = begun.map(|written| written.cause).collect();
    assert_eq!(causes, [Some(1), Some(77)]);
}

#[test]
fn a_controller_that_waits_says_all_of_it_again_to_an_empty_database_and_its_own_event_last() {
    let toy = toy(&[("one", 1), ("two", 2)]);
    toy.restored.set(Some(0));
    toy.run(2);
    let log = toy.log.borrow();
    let things = log.iter().map(|written| {
        let thing = written.thing.as_ref().expect("nothing is removed");
        assert_eq!(thing.stage, Stage::Settled);
        written.key.thing.as_ref().map(|at| at.name.as_str())
    });
    assert_eq!(things.collect::<Vec<_>>(), [Some("one"), Some("two"), None]);
}

#[test]
fn a_removal_that_is_not_sent_outlives_what_the_database_still_holds() {
    let toy = toy(&[("one", 1)]);
    toy.run(2);
    let own = Key {
        host: LAPTOP,
        controller: Toy::NAME,
        thing: None,
    };
    let mut journal = Journal::new(&toy, own);
    let key = journal.key("here", "one");
    let sync = |journal: &mut Journal<'_, Toy>| {
        let synced = journal.sync(true).now_or_never();
        synced.expect("the toy waits for nothing")
    };
    sync(&mut journal).expect("the log is read");
    journal.remove(&key, None);
    toy.answers.borrow_mut().push(Answer::Away);
    assert!(sync(&mut journal).is_err());
    assert!(toy.newest().contains_key(&key));
    journal.refresh();
    sync(&mut journal).expect("the removal is sent");
    assert_eq!(journal.newest(&key), None);
    assert!(!toy.newest().contains_key(&key));
}

#[test]
fn a_thing_that_nothing_marks_is_deleted_only_once_a_declaration_has_wanted_it() {
    let one: Numbers = [("one".to_owned(), 1)].into();
    let place = |wanted: Numbers| -> Places<u8> { [(UNMARKED.to_owned(), wanted)].into() };
    let toy = Toy {
        wanted: [(2, place(one)), (3, place(Numbers::new()))].into(),
        ..Toy::default()
    };
    let by_hand = |value| Found::unmarked(Number { value: Some(value) });
    let numbers = [
        ("one".to_owned(), by_hand(1)),
        ("two".to_owned(), by_hand(2)),
    ];
    toy.account
        .borrow_mut()
        .insert(UNMARKED.to_owned(), numbers.into());
    toy.run(2);
    assert_eq!(toy.writes.get(), 0);
    toy.run(3);
    let account = toy.account.borrow();
    assert_eq!(account[UNMARKED].keys().collect::<Vec<_>>(), ["two"]);
}

#[test]
fn a_controller_that_does_not_adopt_deletes_only_what_it_made() {
    let place = |wanted: &[(&str, u8)]| -> Places<u8> {
        let numbers = wanted
            .iter()
            .map(|(name, value)| ((*name).to_owned(), *value));
        [(UNMARKED.to_owned(), numbers.collect())].into()
    };
    let both = place(&[("found", 1), ("made", 2)]);
    // The database answers, or it is away as the controller begins.
    for answers in [vec![], vec![Answer::Away]] {
        let toy = Toy {
            wanted: [(1, both.clone()), (2, both.clone()), (3, place(&[]))].into(),
            ..Toy::default()
        };
        let by_hand = Found::unmarked(Number { value: Some(7) });
        let there = [("found".to_owned(), by_hand)].into();
        let mut account = toy.account.borrow_mut();
        account.insert(UNMARKED.to_owned(), there);
        drop(account);
        toy.run_as(&Impatient(&toy), 1);
        let value = |name: &str| toy.account.borrow()[UNMARKED][name].state.value;
        assert_eq!([value("found"), value("made")], [Some(1), Some(2)]);
        toy.answers.replace(answers);
        toy.run_as(&Impatient(&toy), 2);
        toy.run_as(&Impatient(&toy), 3);
        let account = toy.account.borrow();
        assert_eq!(account[UNMARKED].keys().collect::<Vec<_>>(), ["found"]);
    }
}
