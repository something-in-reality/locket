//! How a component makes what the declaration says exists: a build, a host's system, a machine, a
//! DNS record, a repository.
//!
//! A [`Controller`] says what is wanted, finds what there is, and plans the difference. [`run`],
//! the same for every controller, makes it, and says of each resource on [`locket.resource.v1`][resource]
//! what it found and does. It plans every step from what it just found, so whatever stops it, the
//! next pass completes: a step may be made twice. It waits for no database, and decides nothing by its
//! events. [`look`] finds and plans as [`run`] does, and makes nothing.
//!
//! # Examples
//!
//! ```
//! use std::collections::BTreeMap;
//!
//! use locket::controller::Part;
//! use locket::schema::Result;
//! use controller::{Change, Controller, Facts, Found, Permit, Resources};
//!
//! /// Makes each directory of the host that the declaration names.
//! struct Directories;
//!
//! impl Controller for Directories {
//!     type Place = ();
//!     type Wanted = Vec<String>;
//!     type State = ();
//!     type Step = String;
//!
//!     async fn wanted(
//!         &self,
//!         _: &Part,
//!         _: &Facts,
//!     ) -> Result<BTreeMap<String, Vec<String>>> {
//!         Ok([("cloud".to_owned(), vec!["/srv".to_owned()])].into())
//!     }
//!
//!     async fn open(&self, _: &str) -> Result<()> {
//!         Ok(())
//!     }
//!
//!     async fn find(
//!         &self,
//!         _: &(),
//!         wanted: &Vec<String>,
//!     ) -> Result<Resources<()>> {
//!         let there = wanted.iter().filter(|path| std::path::Path::new(path).is_dir());
//!         Ok(there.map(|path| (path.clone(), Found::ours(()))).collect())
//!     }
//!
//!     fn plan(wanted: &Vec<String>, found: &Resources<()>) -> Vec<Change<(), String>> {
//!         let missing = wanted.iter().filter(|path| !found.contains_key(*path));
//!         missing.map(|path| Change::to(path, (), vec![path.clone()])).collect()
//!     }
//!
//!     async fn make(&self, _: &(), path: &String, _: &Permit) -> Result<()> {
//!         Ok(std::fs::create_dir_all(path)?)
//!     }
//! }
//!
//! controller::export!(Directories);
//! ```
//!
//! [resource]: locket::schema::resource::Resource

mod events;
#[doc(hidden)]
pub mod exported;
mod facts;
mod json;
mod run;
#[cfg(any(test, feature = "test-utils"))]
pub mod test;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use locket::controller::Part;
use locket::schema::Result;
use serde::Serialize;

pub use facts::Facts;
pub use json::{changed, like};
pub use run::{LOOK, look, run, until};

/// What makes one kind of resource, or a few that are read together. It works in *places*, such as
/// each zone of a provider, or the host it runs on, and finds resources there by name. Its events are by its
/// component's name.
#[expect(
    async_fn_in_trait,
    reason = "a component's futures stay on its one thread"
)]
pub trait Controller {
    /// A place that is open: what each look at it and each step there needs, such as a client with its token,
    /// and the id by which the provider knows it.
    type Place;

    /// What is wanted in a place. What the locket made there, as its mark says, and this no longer has
    /// is deleted. In a place that the declaration no longer has, everything is left as it is.
    type Wanted: PartialEq;

    /// What there is to know of a resource that exists. It is published as JSON, so it holds no
    /// secret: an event that has one is refused.
    type State: Serialize;

    /// One step of a change. It may be made twice.
    type Step;

    /// Returns what `part`, that of the component in a declaration, wants in each place, or `retry` where
    /// that needs what is not among the `facts` yet, such as a host's address.
    async fn wanted(&self, part: &Part, facts: &Facts) -> Result<BTreeMap<String, Self::Wanted>>;

    /// Opens the place `name`, once for all that is found and made there in a pass. `reject` says that it
    /// refuses to be read.
    async fn open(&self, name: &str) -> Result<Self::Place>;

    /// Returns each resource in `place` that has the locket's mark or that `wanted` names, and any
    /// other whose name it could come to need. `reject` says that the place refuses to be read.
    async fn find(
        &self,
        place: &Self::Place,
        wanted: &Self::Wanted,
    ) -> Result<Resources<Self::State>>;

    /// Returns the changes that turn `found` into `wanted`, in the order to make them. It need not
    /// look at whose a resource is: no change of someone else's is made.
    fn plan(
        wanted: &Self::Wanted,
        found: &Resources<Self::State>,
    ) -> Vec<Change<Self::State, Self::Step>>;

    /// Makes one step of a planned change, which `reject` refuses until a newer declaration, or
    /// until the resource is found otherwise.
    async fn make(&self, place: &Self::Place, step: &Self::Step, permit: &Permit) -> Result<()>;
}

/// The resources found in a place, by name.
pub type Resources<T> = BTreeMap<String, Found<T>>;

/// A resource that exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found<T> {
    pub state: T,
    /// Whether the locket may change it, as the place says. Nothing else decides that.
    pub ours: bool,
}

impl<T> Found<T> {
    /// Returns a resource that has the locket's mark, or is a setting: it always exists, or stays once
    /// it is there, and is changed for as long as a declaration names it.
    pub fn ours(state: T) -> Found<T> {
        Found { state, ours: true }
    }

    /// Returns a resource that lacks the locket's mark.
    pub fn theirs(state: T) -> Found<T> {
        Found { state, ours: false }
    }
}

/// A change of one resource, and the steps that make it, in order.
#[derive(Debug, Clone, PartialEq)]
pub struct Change<T, S> {
    pub resource: String,
    /// What is found once the steps are made: `None` where the resource is deleted.
    pub to: Option<T>,
    /// What is deleted with it and cannot be made again, which a person reads before they agree to
    /// the change.
    pub loses: Option<String>,
    /// Why a host restarts for it, which a person reads too: the one that a resource `machine <host>` is
    /// the machine of, or else the controller's own.
    pub restarts: Option<String>,
    /// Or why the change cannot be made.
    pub steps: Result<Vec<S>, String>,
}

impl<T, S> Change<T, S> {
    /// Returns the change of `resource`, whether it exists or not, to `to`.
    pub fn to(resource: impl Into<String>, to: T, steps: Vec<S>) -> Change<T, S> {
        Change {
            resource: resource.into(),
            to: Some(to),
            loses: None,
            restarts: None,
            steps: Ok(steps),
        }
    }

    /// Returns the deletion of `resource`.
    pub fn delete(resource: impl Into<String>, steps: Vec<S>) -> Change<T, S> {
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
    pub fn map<U>(self, step: impl FnMut(S) -> U) -> Change<T, U> {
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
    pub fn losing(self, what: impl Into<String>) -> Change<T, S> {
        Change {
            loses: Some(what.into()),
            ..self
        }
    }

    /// Returns the change as one for which a host restarts if `why` is given.
    #[must_use]
    pub fn restarting(self, why: Option<String>) -> Change<T, S> {
        Change {
            restarts: why,
            ..self
        }
    }

    /// Returns the change as one that cannot be made, for the reason `why`.
    #[must_use]
    pub fn refused(self, why: impl Into<String>) -> Change<T, S> {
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
/// resource: a deletion is left out, and any other change refused.
fn plan<M: Controller>(
    wanted: &M::Wanted,
    found: &Resources<M::State>,
) -> Vec<Change<M::State, M::Step>> {
    let changes = M::plan(wanted, found).into_iter();
    let allowed = changes.filter_map(|change| {
        let theirs = found.get(&change.resource).is_some_and(|found| !found.ours);
        match (theirs, &change.to) {
            (false, _) => Some(change),
            (true, Some(_)) => Some(change.refused(THEIRS)),
            (true, None) => None,
        }
    });
    allowed.collect()
}
