//! [`Role`]: a responsibility a cluster declares once, in `cluster.toml`'s `[roles]`, and the
//! hosts that hold it. On each host holding a role, a [`Service`] carries it out, with its own
//! `Id<Service>` derived from the host seed by the role's name and the [`Inputs`] lock resolves
//! for it. strum derives `Role` from `Inputs`, one variant for each. [`Topology`] is where every
//! role's services are.

use std::collections::{BTreeMap, BTreeSet};

use identity::{EndpointId, Id, Name};
use nix::Platform;
use serde::Serialize;
use serde_with::{DeserializeFromStr, SerializeDisplay};
use strum::{Display, EnumDiscriminants, EnumString, IntoStaticStr};

use crate::error::Error;
use crate::placement::SealedCopy;
use crate::remote::{Remote, Repositories};

/// The inputs lock resolves for a role's service, one variant per role. Its variant is the
/// service's [`Role`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, EnumDiscriminants)]
#[serde(untagged)]
#[strum_discriminants(
    name(Role),
    derive(
        PartialOrd,
        Ord,
        Hash,
        Display,
        EnumString,
        IntoStaticStr,
        SerializeDisplay,
        DeserializeFromStr
    ),
    strum(serialize_all = "lowercase", parse_err_ty = Error, parse_err_fn = refused),
    doc = "A responsibility a cluster declares in `[roles]`, spelled in lowercase: the variant of \
           [`Inputs`] its service reads. Every structure past the declaration maps from it."
)]
pub enum Inputs {
    /// The log, the one totally ordered store of records, whose service reads what build resolves
    /// from the topology.
    Log,
    /// The object store, the durable store of blobs, replicated, whose service reads the topology
    /// alone.
    Object,
    /// The builder, which follows the infra repository and builds each revision, from what
    /// [`Builder`] holds.
    Builder(Box<Builder>),
}

impl Role {
    /// Returns whether more than one host may hold the role: the object store keeps replicas,
    /// and the log and the builder run on one host each.
    pub(crate) fn replicated(self) -> bool {
        matches!(self, Role::Object)
    }
}

/// Returns the name the host seed derives the role's service seed under: the role's own.
impl From<Role> for Name {
    fn from(role: Role) -> Self {
        <&str>::from(role)
            .parse()
            .expect("a role's name is a DNS label")
    }
}

/// Returns the refusal of `text`, an unknown role's spelling.
fn refused(text: &str) -> Error {
    Error::value("a role: `log`, `object` or `builder`", text)
}

/// A service a host runs for a role it holds: its id, and the inputs lock resolves for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Service {
    /// The service's id, which the host seed derives by the role's name.
    pub id: Id<identity::Service>,
    /// What the service reads.
    #[serde(flatten)]
    pub inputs: Inputs,
}

/// The builder's inputs: the platforms the cluster's hosts build for, and the repositories it
/// fetches, each with the read key sealed to its host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct Builder {
    /// Every platform the cluster's hosts build for.
    pub platforms: BTreeSet<Platform>,
    /// The repositories the builder fetches.
    pub repositories: Repositories<Remote>,
    /// The read key of each repository, sealed to the host with the repository's name as each part
    /// of its associated data.
    pub read_keys: Repositories<SealedCopy>,
}

/// Where the cluster's services are, and its members: what every host's system names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Topology {
    /// Each role's services' ids, in the order of their hosts' names.
    pub services: BTreeMap<Role, Vec<Id<identity::Service>>>,
    /// Every host's and every service's endpoint id: the endpoints a host admits.
    pub members: BTreeSet<EndpointId>,
}

#[cfg(test)]
mod tests {
    use super::*;

    // A role's name is its spelling in both files, and the name its service seed derives under.
    #[test]
    fn role_is_named_as_the_grammar_spells_it() {
        for (role, spelled) in [
            (Role::Log, "log"),
            (Role::Object, "object"),
            (Role::Builder, "builder"),
        ] {
            assert_eq!(role.to_string(), spelled);
            assert_eq!(Name::from(role).as_str(), spelled);
            let read: Role = toml::Value::String(spelled.into())
                .try_into()
                .expect("a role");
            assert_eq!(read, role);
        }
    }
}
