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
    /// It trapped or did not load, and is tried again after a wait.
    Restarting(Ended),
    /// The instance of an earlier declaration serves requests while the current one loads, or is
    /// tried again.
    Replacing(Option<Ended>),
    Failed(String),
}

/// Why an instance of a component ended or did not load.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema, thiserror::Error)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub enum Ended {
    #[error("kernel stopped")]
    Stopped,
    #[error("native component not loaded")]
    Native,
    #[error("kernel has no release")]
    Unreleased,
    #[error("failed to read `{file}`: {report}")]
    Read { file: String, report: String },
    #[error("failed to compile: {0}")]
    Compile(String),
    #[error("failed to link: {0}")]
    Link(String),
    #[error("failed to create state: {0}")]
    State(String),
    #[error("failed to instantiate: {0}")]
    Instantiate(String),
    #[error("failed to resolve exports: {0}")]
    Exports(String),
    #[error("trapped: {0}")]
    Trap(String),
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
            Status 6b27a514fe7defb5
            State a7cc398a7e1257cb
        "#]]
        .assert_eq(&schemas!(Declare, Declared, Deploy, Status, State));
    }
}
