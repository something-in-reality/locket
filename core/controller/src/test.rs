//! What a controller's unit tests are written with: a controller that runs without a locket ([`settle`]), and
//! what holds of every controller's plan ([`plans_once`]).

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fmt::Debug;
use std::future::pending;
use std::time::Duration;

use futures::{FutureExt as _, StreamExt as _, stream};
use locket::controller::Part;
use locket::schema::database::Position;
use locket::schema::resource::{Key, Resource, Stage};
use locket::schema::{Name, Result};

use crate::events::{Events, World};
use crate::run::{Following, own};
use crate::{Change, Controller, Facts, Found, Permit, Resources, plan};

/// Checks that nothing is left to plan once the plan of `M` that turns `found` into `wanted` is made:
/// with each change's `to` in place, the next plan has none but what is refused.
///
/// # Panics
///
/// Panics if the next plan has a change.
pub fn plans_once<M>(wanted: &M::Wanted, found: &Resources<M::State>)
where
    M: Controller<State: Clone + Debug, Step: Debug>,
{
    let changes = |found: &Resources<M::State>| {
        let changes = plan::<M>(wanted, found).into_iter();
        changes.filter(|change| change.steps.is_ok())
    };
    let mut made = found.clone();
    for change in changes(found) {
        match change.to {
            Some(state) => made.insert(change.resource, Found::ours(state)),
            None => made.remove(&change.resource),
        };
    }
    let left: Vec<_> = changes(&made).collect();
    assert!(left.is_empty(), "planned again: {left:?}");
}

/// How a controller left a place once it waits for what is newer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settled {
    /// How each resource there was left, by name.
    pub resources: BTreeMap<String, Stage>,
    /// How the controller itself was: [`Stage::Settled`] where all is made, and otherwise with the reason.
    pub controller: Stage,
}

/// Has `controller` make `wanted` in `place`, as [`run`](crate::run) does with a deploy that names each of
/// `losing` as lost, until it has made everything or a request is not answered. `place` has to answer at
/// once, as a stand-in does.
///
/// # Examples
///
/// The numbers of an account, of which a locket makes some:
///
/// ```
/// use std::cell::RefCell;
/// use std::collections::BTreeMap;
///
/// use controller::test::settle;
/// use controller::{Change, Controller, Facts, Found, Permit, Resources};
/// use locket::controller::Part;
/// use locket::schema::Result;
/// use locket::schema::resource::Stage;
///
/// type Numbers = BTreeMap<String, u8>;
///
/// struct Account;
///
/// impl Controller for Account {
///     type Place = RefCell<Numbers>;
///     type Wanted = Numbers;
///     type State = u8;
///     type Step = (String, u8);
///
///     async fn wanted(&self, _: &Part, _: &Facts) -> Result<BTreeMap<String, Numbers>> {
///         unimplemented!("a test says what is wanted")
///     }
///
///     async fn open(&self, _: &str) -> Result<RefCell<Numbers>> {
///         unimplemented!("a test says which place")
///     }
///
///     async fn find(&self, place: &RefCell<Numbers>, _: &Numbers) -> Result<Resources<u8>> {
///         let found = place.borrow().clone().into_iter();
///         Ok(found.map(|(name, number)| (name, Found::ours(number))).collect())
///     }
///
///     fn plan(wanted: &Numbers, found: &Resources<u8>) -> Vec<Change<u8, (String, u8)>> {
///         let differs = |(name, number): &(&String, &u8)| {
///             found.get(*name).is_none_or(|found| found.state != **number)
///         };
///         let changes = wanted.iter().filter(differs);
///         changes.map(|(name, number)| Change::to(name, *number, vec![(name.clone(), *number)])).collect()
///     }
///
///     async fn make(&self, place: &RefCell<Numbers>, step: &(String, u8), _: &Permit) -> Result<()> {
///         place.borrow_mut().insert(step.0.clone(), step.1);
///         Ok(())
///     }
/// }
///
/// let place = RefCell::new(Numbers::new());
/// let left = settle(&Account, &place, &[("one".to_owned(), 1)].into(), &[]);
/// assert_eq!(left.controller, Stage::Settled);
/// assert_eq!(place.borrow()["one"], 1);
/// ```
///
/// # Panics
///
/// Panics if what the controller asks of `place` waits.
#[must_use]
pub fn settle<M: Controller>(
    controller: &M,
    place: &M::Place,
    wanted: &M::Wanted,
    losing: &[&str],
) -> Settled {
    const PLACE: &str = "place";
    let own = own(Name::from_static("host"), Name::from_static("controller"));
    let part = Part {
        losing: losing
            .iter()
            .map(|name| format!("{PLACE}/{name}"))
            .collect(),
        any: true,
        ..Part::default()
    };
    let events = Events::new(own.clone());
    let one = One {
        controller,
        place,
        wanted: [(PLACE.to_owned(), wanted)].into(),
    };
    let parts = stream::iter([Ok::<_, Infallible>(part)]).chain(stream::pending());
    let mut following = Following::new(&one, &Alone, &events, String::new());
    let followed = following.follow(parts).now_or_never();
    assert!(followed.is_none(), "a controller never ends");
    let mut newest = events.all();
    let controller = newest.remove(&own).expect("the place answers at once");
    assert!(
        !matches!(controller.stage, Stage::Making { .. }),
        "the place answers at once"
    );
    let resources = newest.into_iter();
    let resources = resources.filter_map(|(key, it)| Some((key.resource?.name, it.stage)));
    Settled {
        resources: resources.collect(),
        controller: controller.stage,
    }
}

/// A controller with one place, which is open.
struct One<'a, M: Controller> {
    controller: &'a M,
    place: &'a M::Place,
    wanted: BTreeMap<String, &'a M::Wanted>,
}

impl<'a, M: Controller> Controller for One<'a, M> {
    type Place = &'a M::Place;
    type Wanted = &'a M::Wanted;
    type State = M::State;
    type Step = M::Step;

    async fn wanted(&self, _: &Part, _: &Facts) -> Result<BTreeMap<String, &'a M::Wanted>> {
        Ok(self.wanted.clone())
    }

    async fn open(&self, _: &str) -> Result<&'a M::Place> {
        Ok(self.place)
    }

    async fn find(
        &self,
        place: &&'a M::Place,
        wanted: &&'a M::Wanted,
    ) -> Result<Resources<M::State>> {
        self.controller.find(place, wanted).await
    }

    fn plan(wanted: &&'a M::Wanted, found: &Resources<M::State>) -> Vec<Change<M::State, M::Step>> {
        M::plan(wanted, found)
    }

    async fn make(&self, place: &&'a M::Place, step: &M::Step, permit: &Permit) -> Result<()> {
        self.controller.make(place, step, permit).await
    }
}

/// A world without a log, in which no time passes.
struct Alone;

impl World for Alone {
    async fn read(&self, _: &Key) -> Result<Vec<(Position, Resource)>> {
        pending().await
    }

    async fn append(&self, _: &Key, _: Option<&Resource>, _: Option<Position>) -> Result<Position> {
        pending().await
    }

    async fn replaced(&self, _: &Key, _: Option<Position>) {
        pending().await
    }

    async fn sleep(&self, _: Duration) {
        pending().await
    }
}
