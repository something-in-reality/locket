//! [`Role`]: a responsibility a cluster declares once, in `cluster.toml`'s `[roles]`, and the
//! hosts that hold it. A host holding a role carries it out on its own endpoint, with the
//! [`Inputs`] lock resolves for it. strum derives `Role` from `Inputs`, one variant for each.
//! [`Topology`] is which hosts hold each role.

use std::collections::BTreeSet;

use identity::{Host, Id};
use nix::Platform;
use serde::{Deserialize, Serialize};
use serde_with::DeserializeFromStr;
use strum::{Display, EnumDiscriminants, EnumString, IntoStaticStr};

use crate::error::Error;
use crate::placement::SealedCopy;
use crate::remote::{Remote, Repositories};

/// The inputs lock resolves for a role on a host that holds it, one variant per role. Its variant
/// is the [`Role`].
#[derive(Debug, Clone, PartialEq, Eq, EnumDiscriminants)]
#[strum_discriminants(
    name(Role),
    derive(
        PartialOrd,
        Ord,
        Hash,
        Display,
        EnumString,
        IntoStaticStr,
        DeserializeFromStr
    ),
    strum(serialize_all = "lowercase", parse_err_ty = Error, parse_err_fn = refused),
    doc = "A responsibility a cluster declares in `[roles]`, spelled in lowercase: the variant of \
           [`Inputs`] its host reads."
)]
pub enum Inputs {
    /// The log, the one totally ordered store of records, whose host derives its access table
    /// from the topology.
    Log,
    /// The object store, the durable store of blobs, replicated, which reads the topology alone.
    Object,
    /// The builder, which follows the infra repository and builds each revision, from what
    /// [`Builder`] holds.
    Builder(Box<Builder>),
}

/// Returns the refusal of `text`, an unknown role's spelling.
fn refused(text: &str) -> Error {
    Error::value("a role: `log`, `object` or `builder`", text)
}

/// The builder's inputs: the platforms the cluster's hosts build for, and the repositories it
/// fetches, each with the read key sealed to its host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Builder {
    /// Every platform the cluster's hosts build for.
    pub platforms: BTreeSet<Platform>,
    /// The repositories the builder fetches.
    pub repositories: Repositories<Remote>,
    /// The read key of each repository, sealed to the host with the repository's name as each part
    /// of its associated data.
    pub read_keys: Repositories<SealedCopy>,
}

/// Which hosts hold each role, and the cluster's members: what every host's system names. The log
/// and the builder hold one host each, and object hosts are replicas. The generic system's
/// topology is empty.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Topology {
    /// The id of the host that holds the log.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<Id<Host>>,
    /// The ids of the hosts that hold objects.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub object: BTreeSet<Id<Host>>,
    /// The id of the host that holds the builder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub builder: Option<Id<Host>>,
    /// Every host's id: the endpoints a host admits beside the cluster's.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub members: BTreeSet<Id<Host>>,
}

impl Topology {
    /// Returns the roles `host` holds.
    #[must_use]
    pub fn roles(&self, host: Id<Host>) -> BTreeSet<Role> {
        [
            (Role::Log, self.log == Some(host)),
            (Role::Object, self.object.contains(&host)),
            (Role::Builder, self.builder == Some(host)),
        ]
        .into_iter()
        .filter_map(|(role, holds)| holds.then_some(role))
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A role displays and parses as `[roles]` spells it.
    #[test]
    fn role_is_named_as_the_grammar_spells_it() {
        for (role, spelled) in [
            (Role::Log, "log"),
            (Role::Object, "object"),
            (Role::Builder, "builder"),
        ] {
            assert_eq!(role.to_string(), spelled);
            let read: Role = toml::Value::String(spelled.into())
                .try_into()
                .expect("a role");
            assert_eq!(read, role);
        }
    }
}
