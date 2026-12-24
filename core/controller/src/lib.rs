//! How a component makes what the declaration says exists: a build, a host's system, a machine, a
//! DNS record, a repository.
//!
//! A [`Controller`] says what is wanted, finds what there is, and plans the difference. [`run`],
//! the same for every controller, makes it, and says of each resource on [`locket.resource.v1`][resource]
//! what it found and does. It plans every step from what it just found, so whatever stops it, the
//! next pass completes: a step may be made twice. [`look`] finds and plans as [`run`] does, and
//! makes nothing.
//!
//! # Examples
//!
//! ```
//! use std::collections::{BTreeMap, BTreeSet};
//!
//! use locket::Declared;
//! use locket::schema::{Name, Result};
//! use controller::{Change, Found, Controller, Permit, Resources};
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
//!     async fn find(
//!         &self,
//!         _: &str,
//!         wanted: &Vec<String>,
//!         _: &BTreeSet<String>,
//!     ) -> Result<Resources<()>> {
//!         let there = wanted.iter().filter(|path| std::path::Path::new(path).is_dir());
//!         Ok(there.map(|path| (path.clone(), Found::unmarked(()))).collect())
//!     }
//!
//!     fn plan(wanted: &Vec<String>, found: &Resources<()>) -> Vec<Change<String>> {
//!         let missing = wanted.iter().filter(|path| !found.contains_key(*path));
//!         missing.map(|path| Change::to(path, &(), vec![path.clone()])).collect()
//!     }
//!
//!     async fn make(&self, _: &str, path: &String, _: &Permit) -> Result<()> {
//!         Ok(std::fs::create_dir_all(path)?)
//!     }
//! }
//!
//! controller::export!(Directories);
//! ```
//!
//! [resource]: locket::schema::resource::Resource

#[doc(hidden)]
pub mod exported;
mod journal;
mod json;
mod run;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;

use locket::Declared;
use locket::schema::database::Position;
use locket::schema::{Name, Result};
use serde::Serialize;
use serde_json::Value;

pub use json::{changed, like};
pub use locket::schema::resource::Whose;
pub use run::{LOOK, look, run};

/// What makes one kind of resource, or a few that are read together. It works in *places*, such as
/// each zone of a provider, or the host it runs on, and finds resources there by name.
#[expect(
    async_fn_in_trait,
    reason = "a component's futures stay on its one thread"
)]
pub trait Controller {
    const NAME: Name;

    /// Whether nothing is made until the database has said what was refused before, and stores each
    /// change before it is made. It is false of what the database's own host may need.
    const WAITS: bool = true;

    /// Whether what it makes lies outside its own host, as an account of a provider's or a guest
    /// does. Nothing of that changes before a deploy, which shows it.
    const OUTSIDE: bool = true;

    /// Whether a resource that nothing marks is the locket's from when a declaration first wants it.
    /// Where this is false, it is the locket's only if the controller made it, as its newest event
    /// says.
    const ADOPTS: bool = true;

    /// What is wanted in a place. What the locket made there and this no longer has is deleted. In a
    /// place that the declaration no longer has, everything is left as it is.
    type Wanted;

    /// What there is to know of a resource that exists. It is published as JSON, so it holds no
    /// secret.
    type State: Serialize;

    /// One step of a change. It may be made twice.
    type Step;

    /// Returns what `declared` wants in each place, or `retry` where that needs what is not known
    /// yet, such as a machine's address.
    async fn wanted(&self, declared: &Declared) -> Result<BTreeMap<String, Self::Wanted>>;

    /// Returns each resource in `place` that the locket made or that `wanted` names, and any other
    /// whose name it could come to need. `known` has the names of those that are the locket's as
    /// their newest events say, for a place that marks nothing. `reject` says that the place
    /// refuses to be read.
    async fn find(
        &self,
        place: &str,
        wanted: &Self::Wanted,
        known: &BTreeSet<String>,
    ) -> Result<Resources<Self::State>>;

    /// Returns the changes that turn `found` into `wanted`, in the order to make them. It need not
    /// look at whose a resource is: no change of someone else's is made.
    fn plan(wanted: &Self::Wanted, found: &Resources<Self::State>) -> Vec<Change<Self::Step>>;

    /// Returns what goes on of the resource `name` that is left, such as `keeps running, and costs`, or
    /// `None` where it only stays.
    fn remains(_name: &str) -> Option<&'static str> {
        None
    }

    /// Waits until an event that [`wanted`](Controller::wanted) or [`find`](Controller::find) read
    /// is no longer the newest, and returns the newer one's place, the cause of what is then made.
    /// It may be dropped and called again at any time.
    async fn changed(&self) -> Position {
        std::future::pending().await
    }

    /// Does what the component does beside its resources, for as long as it runs. The default is
    /// nothing.
    async fn beside(&self) -> Infallible {
        std::future::pending().await
    }

    /// Makes one step of a planned change, which `reject` refuses until a newer declaration, or
    /// until the resource is found otherwise.
    async fn make(&self, place: &str, step: &Self::Step, permit: &Permit) -> Result<()>;
}

/// The resources found in a place, by name.
pub type Resources<T> = BTreeMap<String, Found<T>>;

/// A resource that exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found<T> {
    pub state: T,
    /// What others need to know of it and only its place can say, such as a machine's address, by
    /// name. Its event carries them.
    pub outputs: BTreeMap<String, String>,
    /// As far as the place says.
    pub whose: Whose,
}

impl<T> Found<T> {
    /// Returns a resource that the locket made, or may change as it is, as a setting of an account.
    pub fn ours(state: T) -> Found<T> {
        Found::whose(state, Whose::Ours)
    }

    /// Returns a resource that is marked as someone else's, or lacks the mark of the locket's.
    pub fn theirs(state: T) -> Found<T> {
        Found::whose(state, Whose::Theirs)
    }

    /// Returns a resource of a kind that carries no mark.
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

    /// Returns the resource with `value` as its output `name`, which others read in its event.
    #[must_use]
    pub fn output(mut self, name: impl Into<String>, value: impl Into<String>) -> Found<T> {
        self.outputs.insert(name.into(), value.into());
        self
    }
}

/// A change of one resource, and the steps that make it, in order.
#[derive(Debug, Clone, PartialEq)]
pub struct Change<S> {
    pub resource: String,
    /// `None` where the resource is deleted.
    pub to: Option<Value>,
    /// What is deleted with it and cannot be made again, which a person reads before they agree to
    /// the change.
    pub loses: Option<String>,
    /// Why a host restarts for it, which a person reads too: the one that a resource `machine <host>` is
    /// the machine of, or else the controller's own.
    pub restarts: Option<String>,
    /// Or why the change cannot be made.
    pub steps: Result<Vec<S>, String>,
}

impl<S> Change<S> {
    /// Returns the change of `resource`, whether it exists or not, to `to`, which must serialize to
    /// JSON.
    pub fn to(resource: impl Into<String>, to: &impl Serialize, steps: Vec<S>) -> Change<S> {
        Change {
            resource: resource.into(),
            to: Some(serde_json::to_value(to).expect("what is wanted serializes to JSON")),
            loses: None,
            restarts: None,
            steps: Ok(steps),
        }
    }

    /// Returns the deletion of `resource`.
    pub fn delete(resource: impl Into<String>, steps: Vec<S>) -> Change<S> {
        Change {
            resource: resource.into(),
            to: None,
            loses: None,
            restarts: None,
            steps: Ok(steps),
        }
    }

    /// Returns the change with each of its steps as `step` returns it, as where a controller's plan
    /// is put together from those of several kinds of resources.
    pub fn map<T>(self, step: impl FnMut(S) -> T) -> Change<T> {
        Change {
            resource: self.resource,
            to: self.to,
            loses: self.loses,
            restarts: self.restarts,
            steps: self
                .steps
                .map(|steps| steps.into_iter().map(step).collect()),
        }
    }

    /// Returns the change as one that deletes `what` with the resource, such as `everything on its
    /// disk`.
    #[must_use]
    pub fn losing(self, what: impl Into<String>) -> Change<S> {
        Change {
            loses: Some(what.into()),
            ..self
        }
    }

    /// Returns the change as one for which a host restarts if `why` is given.
    #[must_use]
    pub fn restarting(self, why: Option<String>) -> Change<S> {
        Change {
            restarts: why,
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

/// Leave to write, which [`run`] gives with each step of a plan. Nothing else creates one, so a
/// client whose writes take one cannot write as its controller finds or plans.
#[derive(Debug)]
pub struct Permit(());

const THEIRS: &str = "it exists, and is not this locket's";

/// Returns the plan of `M` that turns `found` into `wanted`, without a change of someone else's
/// resource: a deletion is left out, and any other change refused. An unmarked resource is the locket's
/// if `known` says that its name was before, or if it is wanted and `M`
/// [adopts](Controller::ADOPTS), and `found` says so afterwards.
fn plan<M: Controller>(
    wanted: &M::Wanted,
    found: &mut Resources<M::State>,
    known: &BTreeSet<String>,
) -> Vec<Change<M::Step>> {
    let mut changes = M::plan(wanted, found);
    let unmarked = found
        .iter_mut()
        .filter(|(_, found)| found.whose == Whose::Unmarked);
    for (name, found) in unmarked {
        let deleted = |change: &Change<_>| change.resource == *name && change.to.is_none();
        if known.contains(name) || M::ADOPTS && !changes.iter().any(deleted) {
            found.whose = Whose::Ours;
        }
    }
    let whose = |change: &Change<_>| found.get(&change.resource).map(|found| found.whose);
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
