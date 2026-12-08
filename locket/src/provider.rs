//! The operations of a provider: plan, then apply.
//!
//! A provider is a component for one vendor account. It handles the package of each
//! [`Resource`] it manages: `cloudflare` handles [`dns`](crate::dns) and
//! [`bucket`](crate::bucket), `google-cloud` handles [`machine`](crate::machine) and
//! [`bucket`](crate::bucket). Every such package carries this one [`Provider`].
//!
//! Several components may handle one resource's package, so the `locket` command, a native
//! component, sends to each provider by its name ([`native::Client`](crate::native::Client)). A
//! provider changes only what it made for this locket.

use postcard_schema::Schema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::{Package, Request};

/// A thing a provider manages.
pub trait Resource: Clone + Serialize + DeserializeOwned + Schema {
    /// The package of its operations, by name and major version: `locket:dns@1`.
    const PACKAGE: &'static str;
}

/// The operations of a provider about the resources `R`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema, derive_more::From)]
pub enum Provider<R> {
    /// Plans the changes.
    Plan(Plan<R>),
    /// Applies changes planned.
    Apply(Apply<R>),
}

impl<R: Resource> Package for Provider<R> {
    const NAME: &'static str = R::PACKAGE;
}

/// Reads what the account holds and returns the changes that make it hold `0`: every resource
/// stated, and none the provider made for this locket that is not. Gets those changes; none
/// where it holds what was stated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Plan<R>(pub Vec<R>);

impl<R: Resource> Request for Plan<R> {
    type Response = Vec<Change<R>>;
    type Package = Provider<R>;
}

/// Makes changes a plan returned. Gets the outcome of each, in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Apply<R>(pub Vec<Change<R>>);

impl<R: Resource> Request for Apply<R> {
    type Response = Vec<Outcome<R>>;
    type Package = Provider<R>;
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
    /// Removes a resource the provider made that is not stated.
    Delete(R),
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

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;
    use crate::dns::Record;

    #[test]
    fn schemas() {
        expect![[r#"
            Provider<Record> 3ed5ff8640d3179b
            Plan<Record> 2546cc3b86cb6af0
            Apply<Record> 08cff10888967992
            Change<Record> e49a916b2be420f2
            Outcome<Record> 29d3f9e8c49def28
        "#]].assert_eq(&schemas!(
            Provider<Record>, Plan<Record>, Apply<Record>, Change<Record>, Outcome<Record>,
        ));
    }
}
