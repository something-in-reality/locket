//! How a component makes what the declaration says exists: a build, a host's system, a machine, a
//! DNS record, a repository.
//!
//! A [`Controller`] says what is wanted, finds what there is, and plans: [`Controller::plan`] is a
//! pure function that returns a [`Change`] for each *thing* that differs, with the steps that make
//! it. [`run`] does the rest, the same for every controller, as the whole of a component's
//! `wasi:cli/run`. It follows the declaration, finds, plans and makes until nothing is left to
//! make, then looks again every [`LOOK`] for what drifted, and at once where what it read has
//! [changed](Controller::changed).
//!
//! Nobody tells a controller what to make. The one call that it answers is
//! `locket:controller/look`, which returns what it would do with a declaration that nobody has
//! deployed ([`look`]): `locket diff`.
//!
//! Only [`run`] writes, through a controller's [`Controller::make`], and only the steps of a plan:
//! `make` takes a [`Permit`], which nothing else can create. A client whose writes take one
//! therefore cannot write as it finds or plans.
//!
//! # What holds
//!
//! - A thing is changed only if it is the locket's ([`Whose`]). One that a declaration wants and
//!   someone else made is refused. One that nothing marks, as a repository of GitHub's, is the
//!   locket's from when a declaration first wants it, so it is deleted only once none does; or, where
//!   the controller does not [adopt](Controller::ADOPTS), as with a guest, from when the locket makes it.
//! - A run that finds what is wanted makes nothing.
//! - Every step is planned from what was just found, so a run that stops between any two steps, or
//!   loses an answer, is completed by the next. A step may therefore be made twice, and the second
//!   time changes nothing.
//! - A change that fails for now ([`Error::Retry`]) is made again after a wait. One that is refused
//!   ([`Error::Reject`]) is not made again until a newer declaration, or until the thing is found
//!   otherwise, as on a machine that lost its disk.
//! - What was found of each thing, and what is being done about it, is its newest event on
//!   [`locket.thing.v1`](locket::schema::thing::Thing), caused by the event that led to it.
//! - A look finds and plans as a run does, and makes and publishes nothing. So what it returns is what the
//!   run then makes, as long as nothing else changes.
//! - What others need to know of a thing and only its place can say, such as a machine's address, is an
//!   [output](Found::output) of it, which its event carries. It is known once the thing exists, so one
//!   who needs it waits for the event.
//!
//! # Examples
//!
//! ```
//! use std::collections::BTreeMap;
//!
//! use locket::Declared;
//! use locket::schema::{Name, Result};
//! use controller::{Change, Found, Controller, Permit, Things};
//!
//! /// Makes each directory of the host that the declaration names.
//! struct Directories;
//!
//! impl Controller for Directories {
//!     const NAME: Name = Name::from_static("directories");
//!
//!     type Wanted = Vec<String>;
//!     type State = ();
//!     type Step = String;
//!
//!     async fn wanted(&self, _: &Declared) -> Result<BTreeMap<String, Vec<String>>> {
//!         Ok([("cloud".to_owned(), vec!["/srv".to_owned()])].into())
//!     }
//!
//!     async fn find(&self, _: &str, wanted: &Vec<String>) -> Result<Things<()>> {
//!         let there = wanted.iter().filter(|path| std::path::Path::new(path).is_dir());
//!         Ok(there.map(|path| (path.clone(), Found::unmarked(()))).collect())
//!     }
//!
//!     fn plan(wanted: &Vec<String>, found: &Things<()>) -> Vec<Change<String>> {
//!         let missing = wanted.iter().filter(|path| !found.contains_key(*path));
//!         missing.map(|path| Change::to(path, &(), vec![path.clone()])).collect()
//!     }
//!
//!     async fn make(&self, _: &str, path: &String, _: &Permit) -> Result<()> {
//!         Ok(std::fs::create_dir_all(path)?)
//!     }
//! }
//! ```
//!
//! [`Error::Retry`]: locket::schema::Error::Retry
//! [`Error::Reject`]: locket::schema::Error::Reject
//! [`Thing`]: locket::schema::thing::Thing
//! [`Thing::outputs`]: locket::schema::thing::Thing::outputs

mod journal;
mod json;
mod run;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use locket::Declared;
use locket::schema::database::Position;
use locket::schema::{Name, Result};
use serde::Serialize;
use serde_json::Value;

pub use json::{changed, like};
pub use locket::schema::thing::Whose;
pub use run::{LOOK, look, run};

/// What makes one kind of thing, or a few that are read together.
///
/// A controller works in *places*, such as each zone of a vendor, or the host it runs on. In each
/// place it finds things by name, such as `record www.example.org A`.
#[expect(
    async_fn_in_trait,
    reason = "a component's futures stay on its one thread"
)]
pub trait Controller {
    /// The component's name.
    const NAME: Name;

    /// Whether nothing is made until the database has said what was refused before, and stores each
    /// change before it is made. A controller that makes the database's own host cannot wait for
    /// it, and publishes what it did once the database answers.
    const WAITS: bool = true;

    /// Whether what it makes lies outside its own host, as an account of a vendor's or a guest does.
    /// Nothing of it changes from a declaration that nobody has deployed
    /// ([`undeployed`](locket::schema::declaration::Declaration::undeployed)): each change is refused
    /// until a deploy, which shows it. A host's own system and files wait for nobody.
    const OUTSIDE: bool = true;

    /// Whether a thing that nothing marks is the locket's from when a declaration first wants it. Where
    /// this is false, it is the locket's only if the controller made it, as the thing's newest event
    /// says. It changes any that a declaration wants, and deletes none but the locket's.
    const ADOPTS: bool = true;

    /// What is wanted in a place. The default is nothing, which is wanted of a place that the
    /// declaration no longer has: what the locket made there is deleted.
    type Wanted: Default;

    /// What there is to know of a thing that exists. It is published as JSON, so it holds no secret. A
    /// [`Found`] says whose the thing is, so its mark is not part of it.
    type State: Serialize;

    /// One step of a change. It may be made twice.
    type Step;

    /// Returns what `declared` wants in each place. It may read what the database says of other
    /// things, such as a machine's address.
    ///
    /// # Errors
    ///
    /// `retry` where something it needs is not known yet.
    async fn wanted(&self, declared: &Declared) -> Result<BTreeMap<String, Self::Wanted>>;

    /// Returns each thing in `place` that the locket made or that `wanted` names, and any other whose
    /// name it could come to need.
    ///
    /// # Errors
    ///
    /// `retry` where the place does not answer now, and `reject` where it refuses, which the
    /// controller's event says at once. It is read again soon after either.
    async fn find(&self, place: &str, wanted: &Self::Wanted) -> Result<Things<Self::State>>;

    /// Returns the changes that turn `found` into `wanted`, in the order to make them: none where
    /// they agree. It need not look at whose a thing is: the loop leaves out the deletion of someone
    /// else's, and refuses any other change of it.
    fn plan(wanted: &Self::Wanted, found: &Things<Self::State>) -> Vec<Change<Self::Step>>;

    /// Waits until an event that [`wanted`](Controller::wanted) or [`find`](Controller::find) read
    /// is no longer the newest, such as a host's address or a build, and returns the newer one's
    /// place. It ends a wait for the next look, and is the cause of what is then made. It may be
    /// dropped and called again at any time. The default never ends.
    async fn changed(&self) -> Position {
        std::future::pending().await
    }

    /// Makes one step of a planned change. It succeeds if the step was made before.
    ///
    /// # Errors
    ///
    /// `retry` where the same step may succeed later, and `reject` where it is refused.
    async fn make(&self, place: &str, step: &Self::Step, permit: &Permit) -> Result<()>;
}

/// The things found in a place, by name.
pub type Things<T> = BTreeMap<String, Found<T>>;

/// A thing that exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found<T> {
    /// What it is.
    pub state: T,
    /// What others need to know of it, by name ([`Thing::outputs`](locket::schema::thing::Thing::outputs)).
    pub outputs: BTreeMap<String, String>,
    /// Whose it is, as far as the place says.
    pub whose: Whose,
}

impl<T> Found<T> {
    /// Returns a thing that the locket made, or may change as it is, as a setting of an account.
    pub fn ours(state: T) -> Found<T> {
        Found::whose(state, Whose::Ours)
    }

    /// Returns a thing that is marked as someone else's, or lacks the mark of the locket's.
    pub fn theirs(state: T) -> Found<T> {
        Found::whose(state, Whose::Theirs)
    }

    /// Returns a thing of a kind that carries no mark.
    pub fn unmarked(state: T) -> Found<T> {
        Found::whose(state, Whose::Unmarked)
    }

    fn whose(state: T, whose: Whose) -> Found<T> {
        let outputs = BTreeMap::new();
        Found {
            state,
            outputs,
            whose,
        }
    }

    /// Returns the thing with `value` as its output `name`, which others read in its event.
    #[must_use]
    pub fn output(mut self, name: impl Into<String>, value: impl Into<String>) -> Found<T> {
        self.outputs.insert(name.into(), value.into());
        self
    }
}

/// A change of one thing, and the steps that make it, in order.
#[derive(Debug, Clone, PartialEq)]
pub struct Change<S> {
    /// The thing's name.
    pub thing: String,
    /// What the declaration configures of it, or `None` where it is deleted.
    pub to: Option<Value>,
    /// What is deleted with it and cannot be made again, which a person reads before they agree to the
    /// change.
    pub loses: Option<String>,
    /// The steps, or why the change cannot be made.
    pub steps: Result<Vec<S>, String>,
}

impl<S> Change<S> {
    /// Returns the change of `thing`, whether it exists or not, to `to`.
    ///
    /// # Panics
    ///
    /// Panics if `to` does not serialize to JSON.
    pub fn to(thing: impl Into<String>, to: &impl Serialize, steps: Vec<S>) -> Change<S> {
        Change {
            thing: thing.into(),
            to: Some(serde_json::to_value(to).expect("what is wanted serializes to JSON")),
            loses: None,
            steps: Ok(steps),
        }
    }

    /// Returns the deletion of `thing`.
    pub fn delete(thing: impl Into<String>, steps: Vec<S>) -> Change<S> {
        Change {
            thing: thing.into(),
            to: None,
            loses: None,
            steps: Ok(steps),
        }
    }

    /// Returns the change with each of its steps as `step` makes it another's, as where a
    /// controller's plan is put together from the plans of several kinds of things.
    pub fn map<T>(self, step: impl FnMut(S) -> T) -> Change<T> {
        Change {
            thing: self.thing,
            to: self.to,
            loses: self.loses,
            steps: self
                .steps
                .map(|steps| steps.into_iter().map(step).collect()),
        }
    }

    /// Returns the change as one that deletes `what` with the thing, such as `everything on its disk`.
    #[must_use]
    pub fn losing(self, what: impl Into<String>) -> Change<S> {
        Change {
            loses: Some(what.into()),
            ..self
        }
    }

    /// Returns the change as one that cannot be made, for the reason `why`.
    #[must_use]
    pub fn refused(self, why: impl Into<String>) -> Change<S> {
        Change {
            steps: Err(why.into()),
            ..self
        }
    }
}

/// Leave to write, which [`run`] gives with each step of a plan. Nothing else creates one.
#[derive(Debug)]
pub struct Permit(());

/// Why a change of someone else's thing is refused.
const THEIRS: &str = "it exists, and is not this locket's";

/// Returns the plan of `M` that turns `found` into `wanted`. Someone else's thing is never changed: a
/// deletion of it is left out, and any other change of it is refused. An unmarked thing is the locket's
/// if `known` says that its name was before, or if it is wanted and `M` [adopts](Controller::ADOPTS),
/// and `found` says so afterwards; a deletion of any other is left out.
fn plan<M: Controller>(
    wanted: &M::Wanted,
    found: &mut Things<M::State>,
    known: impl Fn(&str) -> bool,
) -> Vec<Change<M::Step>> {
    let mut changes = M::plan(wanted, found);
    let unmarked = found
        .iter_mut()
        .filter(|(_, found)| found.whose == Whose::Unmarked);
    for (name, found) in unmarked {
        let deleted = |change: &Change<_>| change.thing == *name && change.to.is_none();
        if known(name) || M::ADOPTS && !changes.iter().any(deleted) {
            found.whose = Whose::Ours;
        }
    }
    let whose = |change: &Change<_>| found.get(&change.thing).map(|found| found.whose);
    changes.retain(|change| match whose(change) {
        Some(Whose::Theirs | Whose::Unmarked) => change.to.is_some(),
        Some(Whose::Ours) | None => true,
    });
    let checked = changes.into_iter().map(|change| match whose(&change) {
        Some(Whose::Theirs) => change.refused(THEIRS),
        _ => change,
    });
    checked.collect()
}
