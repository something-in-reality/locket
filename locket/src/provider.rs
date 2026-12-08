//! The requests of a provider: plan, then apply.
//!
//! A provider is a component for one vendor account. It handles the package of each
//! [`Resource`] it manages: `cloudflare` handles [`dns`](crate::dns) and
//! [`bucket`](crate::bucket), `google-cloud` handles [`machine`](crate::machine) and
//! [`bucket`](crate::bucket). Every such package carries this one [`Request`].
//!
//! Several components may handle one resource's package, so no world imports its `client`: an
//! operator sends to each provider by its component's name. A provider changes only what it made
//! for this locket.

use postcard_schema::Schema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// A thing a provider manages.
pub trait Resource: Clone + Serialize + DeserializeOwned + Schema {
    /// The package of its requests, by name and major version: `locket:dns@1`.
    const PACKAGE: &'static str;
}

/// A request of a provider about the resources `R`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Request<R> {
    /// Reads what the account holds and returns the changes that make it hold `0`: every
    /// resource stated, and none the provider made for this locket that is not. Gets
    /// [`Response::Planned`].
    Plan(Vec<R>),
    /// Makes changes a plan returned. Gets [`Response::Applied`].
    Apply(Vec<Change<R>>),
}

impl<R: Resource> crate::Request for Request<R> {
    const PACKAGE: &'static str = R::PACKAGE;
    type Response = Response<R>;
}

/// One change to an account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Change<R> {
    /// Makes a resource the account lacks.
    Create(R),
    /// Changes a resource the account holds.
    Update {
        /// The resource as the account holds it.
        from: R,
        /// The resource as stated.
        to: R,
    },
    /// Removes a resource the provider made that is no longer stated.
    Delete(R),
}

/// A response of a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Response<R> {
    /// The changes that make the account hold what was stated; none where it does.
    Planned(Vec<Change<R>>),
    /// The outcome of each change applied, in order.
    Applied(Vec<Outcome<R>>),
}

/// The outcome of one change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Outcome<R> {
    /// The resource as the account now holds it, with what the account assigned it.
    Made(R),
    /// The resource is removed.
    Deleted,
    /// The change failed, and why.
    Failed(String),
}
