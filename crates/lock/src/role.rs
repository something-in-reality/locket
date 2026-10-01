//! [`Role`]: a responsibility a cluster declares once, in `cluster.toml`'s `[roles]`, and the
//! hosts that hold it. On each host holding a role, a service carries it out, with its own
//! `Id<Service>` derived from the host seed by the role's name. [`Roles`] are the roles one host
//! holds with their settings, and [`Topology`] is where every role's services are.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use identity::{EndpointId, Id, Name, Service};
use nix::System;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::placement::SealedCopy;
use crate::remote::{Remote, Repositories};

/// A responsibility a cluster declares in `[roles]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// The log: the one totally ordered store of records.
    Log,
    /// The object store: the durable store of blobs, replicated.
    Object,
    /// The builder: follows the infra repository and builds each revision.
    Builder,
}

impl Role {
    /// Every role, in the order the grammar writes them.
    pub const ALL: [Role; 3] = [Role::Log, Role::Object, Role::Builder];

    /// Returns the role's name, as `cluster.toml` and `cluster.lock` spell it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Log => "log",
            Role::Object => "object",
            Role::Builder => "builder",
        }
    }

    /// Returns the name the host seed derives the role's service seed under.
    pub(crate) fn name(self) -> Name {
        self.as_str().parse().expect("a role's name is a DNS label")
    }

    /// Returns whether more than one host may hold the role: the object store keeps replicas,
    /// and the log and the builder run on one host each.
    pub(crate) fn replicated(self) -> bool {
        matches!(self, Role::Object)
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

impl FromStr for Role {
    type Err = Error;

    /// Parses a role's name.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] when the text names no role.
    fn from_str(text: &str) -> Result<Self> {
        Role::ALL
            .into_iter()
            .find(|role| role.as_str() == text)
            .ok_or_else(|| Error::value("a role: `log`, `object` or `builder`", text))
    }
}

/// The roles one host holds, each with its settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Roles {
    /// The log, where the host holds it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<Log>,
    /// The object store, where the host holds it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub object: Option<Object>,
    /// The builder, where the host holds it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub builder: Option<Builder>,
}

/// The log as a host holds it, which takes no settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Log {}

/// The object store as a host holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct Object {
    /// The days a superseded blob is kept.
    pub grace_days: u32,
}

/// The builder as a host holds it: nix's settings, the systems the cluster's hosts build for, and
/// the repositories it fetches with the read key sealed to it for each.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct Builder {
    /// nix's `max-jobs`.
    pub jobs: u32,
    /// nix's `cores`, where 0 gives each job the machine.
    pub cores: u32,
    /// Every system the cluster's hosts build for.
    pub systems: BTreeSet<System>,
    /// The repositories the builder fetches.
    pub repositories: Repositories<Remote>,
    /// The read key of each repository, sealed to the host with the repository's name as each part
    /// of its associated data.
    pub read_keys: Repositories<SealedCopy>,
}

/// Where the cluster's services are, and its members: what every host's system names.
///
/// Each role's list holds the ids of the services carrying it out, and `members` holds every
/// host's id and every service's id, the endpoints a host admits.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Topology {
    /// The log's service.
    pub log: Vec<Id<Service>>,
    /// The object stores' services.
    pub object: Vec<Id<Service>>,
    /// The builder's service.
    pub builder: Vec<Id<Service>>,
    /// Every host's and every service's endpoint id, sorted.
    pub members: Vec<EndpointId>,
}
