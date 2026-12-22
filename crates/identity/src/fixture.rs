//! Test fixtures: the known-answer root seed, and a proptest strategy for ids.

use proptest::prelude::*;
use zeroize::Zeroizing;

use crate::{Id, Level, Root, Seed};

/// Returns the known-answer root seed: the bytes 0 to 31.
pub(crate) fn known_root() -> Seed<Root> {
    seed(std::array::from_fn(|at| {
        u8::try_from(at).expect("at most 31")
    }))
}

/// Returns the seed of `bytes` at level `L`.
pub(crate) fn seed<L: Level>(bytes: [u8; 32]) -> Seed<L> {
    Seed::new(Zeroizing::new(bytes))
}

/// Returns a strategy of ids at level `L`, each the id of a random seed.
pub(crate) fn id<L: Level>() -> impl Strategy<Value = Id<L>> {
    any::<[u8; 32]>().prop_map(|bytes| seed::<L>(bytes).id())
}
