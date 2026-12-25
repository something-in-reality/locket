//! The requests that a kernel handles, and [`Status`], which it publishes on each change and on a
//! timer.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};
use serde_with::base64::Base64;
use serde_with::{MapSkipError, serde_as};

use crate::nix::StorePath;
use crate::{Event, Name, TopicName};

include!(concat!(env!("OUT_DIR"), "/kernel/host.rs"));
include!(concat!(env!("OUT_DIR"), "/kernel/deploy.rs"));

/// How a program ended: the `exit` of `locket:kernel/types`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
#[cfg_attr(
    feature = "wasmtime",
    derive(
        wasmtime::component::ComponentType,
        wasmtime::component::Lift,
        wasmtime::component::Lower
    ),
    component(variant)
)]
pub enum Exit {
    #[cfg_attr(feature = "wasmtime", component(name = "exited"))]
    Exited(u8),
    #[cfg_attr(feature = "wasmtime", component(name = "signaled"))]
    Signaled(u8),
}

impl Exit {
    #[must_use]
    pub fn success(self) -> bool {
        self == Exit::Exited(0)
    }
}

impl std::fmt::Display for Exit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Exit::Exited(status) => write!(f, "exited with status {status}"),
            Exit::Signaled(signal) => write!(f, "was terminated by signal {signal}"),
        }
    }
}

/// What a host's kernel runs, and where it is reached.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Status {
    pub host: Name,
    pub version: String,
    pub serial: Option<u64>,
    /// Tells the declaration from another of the same serial.
    #[serde_as(as = "Option<Base64>")]
    pub digest: Option<Vec<u8>>,
    #[serde_as(as = "MapSkipError<_, _>")]
    pub components: BTreeMap<Name, Component>,
    /// The addresses of its interfaces, and those at which its relays observe it.
    pub addresses: BTreeSet<IpAddr>,
}

impl Event for Status {
    const TOPIC: TopicName = TopicName::from_static("locket.status.v2");
    type Key = Name;

    fn key(&self) -> Option<Name> {
        Some(self.host.clone())
    }
}

/// A component that a host runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Component {
    /// Its file in the host's system, or `None` for a native one, which is the kernel's own.
    pub version: Option<StorePath>,
    pub state: State,
}

/// Whether a component runs as the host's system has it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
#[serde(tag = "is", rename_all = "kebab-case")]
pub enum State {
    Running,
    Loading,
    /// It trapped or did not load, for this reason, and is tried again after a wait.
    Restarting {
        why: String,
    },
    /// The instance of the version before serves requests while this one loads, or is tried again for
    /// this reason.
    Replacing {
        why: Option<String>,
    },
    /// One of a later release, that this one does not know.
    #[serde(other)]
    Unknown,
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn schemas() {
        expect![[r#"
            Declare e5e0f45b0bfd7785
            Declared 5fccca861d485b3c
            Deploy 88f04ad78890e1d4
        "#]]
        .assert_eq(&schemas!(Declare, Declared, Deploy));
    }
}
