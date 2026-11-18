//! [`Role`]: a responsibility a cluster declares once, in `cluster.toml`'s `[roles]`, and the
//! hosts that hold it. A host holding a role carries it out on its own endpoint, with the
//! [`Inputs`] lock resolves for it. strum derives `Role` from `Inputs`, one variant for each.

use std::collections::BTreeSet;

use nix::Platform;
use serde::{Deserialize, Serialize};
use strum::{Display, EnumDiscriminants, IntoStaticStr};

/// The inputs lock resolves for a role on a host that holds it, one variant per role. Its variant
/// is the [`Role`].
#[derive(Debug, Clone, PartialEq, Eq, EnumDiscriminants)]
#[strum_discriminants(
    name(Role),
    derive(PartialOrd, Ord, Hash, Display, IntoStaticStr),
    strum(serialize_all = "lowercase"),
    doc = "A responsibility a cluster declares in `[roles]`, spelled in lowercase: the variant of \
           [`Inputs`] its host reads."
)]
pub enum Inputs {
    /// The log, the one totally ordered store of records. One host holds it.
    Log,
    /// The object store, the durable store of closures.
    Object,
    /// The builder, which builds the systems the declaration assigns it.
    Builder(Builder),
}

/// The builder's inputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Builder {
    /// The platforms the builder builds for under emulation: those of the hosts assigned to it
    /// other than its own, NixOS's `boot.binfmt.emulatedSystems`.
    pub emulated_systems: BTreeSet<Platform>,
}

#[cfg(test)]
mod tests {
    use super::*;

    // A role displays as `[roles]` spells it.
    #[test]
    fn role_is_named_as_the_grammar_spells_it() {
        for (role, spelled) in [
            (Role::Log, "log"),
            (Role::Object, "object"),
            (Role::Builder, "builder"),
        ] {
            assert_eq!(role.to_string(), spelled);
        }
    }
}
