//! Test fixtures: the known-answer root seed, a declaration, and proptest strategies for names and
//! ids.

use std::collections::BTreeMap;

use locket::Name;
use locket::declaration::Declaration;
use proptest::prelude::*;
use zeroize::Zeroizing;

use crate::{Id, Level, Root, Seed};

/// The known-answer root seed: the bytes 0 to 31, as a root seed file holds them.
pub(crate) const ROOT: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

/// The DNS label grammar as a proptest regex.
pub(crate) const LABEL: &str = "[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?";

/// Returns the known-answer root seed, read through [`Seed::read`].
pub(crate) fn known_root() -> Seed<Root> {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("root.seed");
    std::fs::write(&path, format!("{ROOT}\n")).expect("writing the root seed file");
    Seed::read(&path).expect("the known-answer root seed")
}

/// Returns the seed of `bytes` at level `L`.
pub(crate) fn seed<L: Level>(bytes: [u8; 32]) -> Seed<L> {
    Seed::new(Zeroizing::new(bytes))
}

/// Returns a strategy of DNS labels.
pub(crate) fn name() -> impl Strategy<Value = Name> {
    LABEL.prop_map(|text| text.parse().expect("the regex generates DNS labels"))
}

/// Returns the declaration of the locket `test` with `serial`, which states nothing else.
pub(crate) fn declaration(serial: u64) -> Declaration {
    Declaration {
        locket: Name::from_static("test"),
        serial,
        hosts: BTreeMap::new(),
        stores: Vec::new(),
        components: BTreeMap::new(),
        topics: BTreeMap::new(),
        issuer: None,
    }
}

/// Returns a strategy of ids at level `L`, each the id of a random seed.
pub(crate) fn id<L: Level>() -> impl Strategy<Value = Id<L>> {
    any::<[u8; 32]>().prop_map(|bytes| seed::<L>(bytes).id())
}
