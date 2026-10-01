//! Test fixtures: the known-answer root seed, and proptest strategies for names and ids.

use proptest::prelude::*;
use zeroize::Zeroizing;

use crate::{Id, Level, Name, Root, Seed};

/// The known-answer root seed: the bytes 0 to 31, as an operator's root seed file holds them.
pub(crate) const ROOT: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

/// The DNS label grammar as a proptest regex.
pub(crate) const LABEL: &str = "[a-z]([a-z0-9-]{0,61}[a-z0-9])?";

/// Returns the known-answer root seed, read from a file through [`Seed::load`].
pub(crate) fn known_root() -> Seed<Root> {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("root.seed");
    std::fs::write(&path, format!("{ROOT}\n")).expect("writing the root seed file");
    Seed::load(&path).expect("the known-answer root seed")
}

/// Returns the seed of `bytes` at level `L`.
pub(crate) fn seed<L: Level>(bytes: [u8; 32]) -> Seed<L> {
    Seed::new(Zeroizing::new(bytes))
}

/// Returns a strategy of DNS labels.
pub(crate) fn name() -> impl Strategy<Value = Name> {
    LABEL.prop_map(|text| text.parse().expect("the regex generates DNS labels"))
}

/// Returns a strategy of ids at level `L`, each the id of a random seed.
pub(crate) fn id<L: Level>() -> impl Strategy<Value = Id<L>> {
    any::<[u8; 32]>().prop_map(|bytes| seed::<L>(bytes).id())
}
