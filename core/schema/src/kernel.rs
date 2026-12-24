//! The requests that a kernel handles, and [`Status`], which it publishes on each change and on a
//! timer.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Status {
    pub host: Name,
    pub version: String,
    pub serial: Option<u64>,
    /// Tells the declaration from another of the same serial.
    pub digest: Option<Vec<u8>>,
    pub components: BTreeMap<Name, State>,
    /// The addresses of its interfaces, and those at which its relays observe it.
    pub addresses: BTreeSet<IpAddr>,
}

impl Event for Status {
    const TOPIC: TopicName = TopicName::from_static("locket.status.v1");
    type Key = Name;

    fn key(&self) -> Name {
        self.host.clone()
    }
}

/// Whether a component runs as declared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub enum State {
    Running,
    Loading,
    /// Its WebAssembly is not on the host yet.
    Missing {
        file: String,
    },
    /// It trapped or did not load, for this reason, and is tried again after a wait.
    Restarting(String),
    /// The instance of an earlier declaration serves requests while the current one loads, or is
    /// tried again for this reason.
    Replacing(Option<String>),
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
            Status 64b5015e57fac56c
            State 76d0410c255febbc
        "#]]
        .assert_eq(&schemas!(Declare, Declared, Deploy, Status, State));
    }
}
