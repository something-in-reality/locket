//! What holds of the plan of every controller, for its unit tests.

use std::fmt::Debug;

use crate::{Controller, Found, Resources, plan};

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
