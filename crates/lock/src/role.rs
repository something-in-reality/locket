//! [`Role`]: a responsibility a cluster declares once, in `cluster.toml`'s `[roles]`, and the
//! hosts that hold it. On each host holding a role, a service carries it out, with its own
//! `Id<Service>` derived from the host seed by the role's name.

use std::fmt;
use std::str::FromStr;

use identity::Name;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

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
