//! The requests a kernel handles and the events it publishes.
//!
//! The kernel is the native component [`native::KERNEL`](crate::native::KERNEL), on every host. It
//! handles [`Declare`], which hands it declarations, [`Declared`], which requests those it keeps, and
//! [`Deploy`], with which a user of its host signs one. It publishes
//! [`Status`], which lists what it runs and the addresses of its endpoint, on each change and on a
//! timer.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::{Event, Name, TopicName};

include!(concat!(env!("OUT_DIR"), "/kernel/host.rs"));
include!(concat!(env!("OUT_DIR"), "/kernel/deploy.rs"));

/// How a program ended: the `exit` of `locket:kernel/types`,
/// which every binding of the WIT takes as this type.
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
    /// It exited with this status.
    #[cfg_attr(feature = "wasmtime", component(name = "exited"))]
    Exited(u8),
    /// A signal of this number terminated it.
    #[cfg_attr(feature = "wasmtime", component(name = "signaled"))]
    Signaled(u8),
}

impl Exit {
    /// Returns whether the program exited with status 0.
    #[must_use]
    pub fn success(self) -> bool {
        self == Exit::Exited(0)
    }
}

impl std::fmt::Display for Exit {
    /// Writes how the program ended: `exited with status 1`, or `was terminated by signal 9`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Exit::Exited(status) => write!(f, "exited with status {status}"),
            Exit::Signaled(signal) => write!(f, "was terminated by signal {signal}"),
        }
    }
}

/// The components that a host's kernel runs, and the addresses of its endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Status {
    /// The host's name.
    pub host: Name,
    /// The kernel's version.
    pub version: String,
    /// The serial of the declaration that the kernel applies, or `None` if it has none.
    pub serial: Option<u64>,
    /// The digest of that declaration, which tells it from another of the same serial.
    pub digest: Option<Vec<u8>>,
    /// The state of each component that the declaration assigns to the host, by name.
    pub components: BTreeMap<Name, State>,
    /// The IP addresses of the kernel's endpoint: the addresses of its interfaces, and the
    /// addresses at which its relays observe it, which are public if the host is reachable from
    /// the internet.
    pub addresses: BTreeSet<IpAddr>,
}

impl Event for Status {
    const TOPIC: TopicName = TopicName::from_static("locket.status.v1");
    type Key = Name;

    fn key(&self) -> Name {
        self.host.clone()
    }
}

/// Whether a component is running as declared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub enum State {
    /// The component is serving requests.
    Running,
    /// The component's instance is loading.
    Loading,
    /// The component's WebAssembly file is not on the host yet.
    Missing {
        /// The file.
        file: String,
    },
    /// The component trapped or failed to load, and is being restarted with backoff.
    Restarting(Ended),
    /// An instance of an earlier declaration of the component is serving requests, while the
    /// instance of the current declaration is loading, or has failed with the given error and is
    /// being loaded again with backoff.
    Replacing(Option<Ended>),
    /// The component does not run as declared, for this reason: the kernel, while it keeps a
    /// newer declaration whose format it cannot read.
    Failed(String),
}

/// The reason an instance of a component ended or did not load, as reported by wasmtime or the
/// system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema, thiserror::Error)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub enum Ended {
    /// The kernel stopped.
    #[error("kernel stopped")]
    Stopped,
    /// The component is native, and is not loaded.
    #[error("native component not loaded")]
    Native,
    /// The component comes from the release, and the kernel has no release.
    #[error("kernel has no release")]
    Unreleased,
    /// The component's WebAssembly file cannot be read.
    #[error("failed to read `{file}`: {report}")]
    Read {
        /// The file.
        file: String,
        /// The reason the read failed.
        report: String,
    },
    /// The component's WebAssembly is not a valid component.
    #[error("failed to compile: {0}")]
    Compile(String),
    /// An import is not linked.
    #[error("failed to link: {0}")]
    Link(String),
    /// The component's state could not be created.
    #[error("failed to create state: {0}")]
    State(String),
    /// The instance does not start.
    #[error("failed to instantiate: {0}")]
    Instantiate(String),
    /// An export does not resolve, or has a function that no request can call.
    #[error("failed to resolve exports: {0}")]
    Exports(String),
    /// The instance trapped, or its `wasi:cli/run` returned an error.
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
