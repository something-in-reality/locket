//! What a kernel handles and publishes.
//!
//! The kernel is the native component [`native::KERNEL`](crate::native::KERNEL), on every host. It
//! handles [`Declare`], which hands it a signed declaration, and [`Declared`], which asks for the
//! one it keeps; it publishes [`Status`], what it runs and the addresses its endpoint holds, at
//! each change and on a timer, and [`Diagnostic`], each line its components write to standard
//! error.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::declaration::Declaration;
use crate::{Event, Name, TopicName};

include!(concat!(env!("OUT_DIR"), "/kernel.rs"));

/// What a host's kernel runs, and where its endpoint is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Status {
    /// The host's name.
    pub host: Name,
    /// The kernel's version.
    pub version: String,
    /// The serial of the declaration it applies; `None` where it holds none.
    pub serial: Option<u64>,
    /// Each component the declaration places on the host, by name.
    pub components: BTreeMap<Name, State>,
    /// The IP addresses the kernel's endpoint holds: its interfaces', and those its relays
    /// observe it at, which are public where the host is reached from the internet.
    pub addresses: BTreeSet<IpAddr>,
}

impl Event for Status {
    const TOPIC: TopicName = TopicName::from_static("locket:status@4");
    type Key = Name;

    fn key(&self) -> Name {
        self.host.clone()
    }

    /// Returns whether `host` is the host `key` names: a host's status is its own.
    fn writes(_: &Declaration, host: &Name, key: &Name) -> bool {
        host == key
    }
}

/// Whether a component runs as the declaration states it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum State {
    /// It serves requests.
    Running,
    /// Its instance loads.
    Loading,
    /// Its WebAssembly's file is not on the host yet.
    Missing {
        /// The file.
        file: String,
    },
    /// It trapped or failed to load, and is restarted with backoff.
    Restarting(Ended),
    /// Its instance of an earlier statement serves requests, and the instance of the statement
    /// the declaration makes loads, or failed as stated and is loaded again with backoff.
    Replacing(Option<Ended>),
}

/// Why an instance of a component ended, or did not load: wasmtime's or the system's report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema, thiserror::Error)]
pub enum Ended {
    /// The kernel stopped.
    #[error("the kernel stopped")]
    Stopped,
    /// The component is native, and is not loaded.
    #[error("a native component is not loaded")]
    Native,
    /// The component is of the release, and the kernel has none.
    #[error("the kernel has no release")]
    Unreleased,
    /// Its WebAssembly's file does not read.
    #[error("reading `{file}` failed: {report}")]
    Read {
        /// The file.
        file: String,
        /// Why.
        report: String,
    },
    /// Its WebAssembly is no component.
    #[error("compiling failed: {0}")]
    Compile(String),
    /// An import is not linked.
    #[error("linking failed: {0}")]
    Link(String),
    /// Its state is not made.
    #[error("its state is not made: {0}")]
    State(String),
    /// The instance does not start.
    #[error("instantiating failed: {0}")]
    Instantiate(String),
    /// An export does not resolve.
    #[error("its exports do not resolve: {0}")]
    Exports(String),
    /// The instance trapped, or its `wasi:cli/run` returned an error.
    #[error("it trapped: {0}")]
    Trap(String),
}

/// A line a component wrote to standard error. The kernel of the component's host publishes
/// it, so the line's host is its event's author's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Diagnostic {
    /// The component, on its event's author's host.
    pub component: Name,
    /// The line, with no line ending.
    pub line: String,
    /// The lines of the component the kernel did not take since its last diagnostic: those it
    /// wrote while the kernel held as many as it holds.
    pub lost: u64,
}

impl Event for Diagnostic {
    const TOPIC: TopicName = TopicName::from_static("locket:diagnostic@3");
    type Key = ();

    fn key(&self) {}
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn schemas() {
        expect![[r#"
            Declare 9107caf6f173e0f0
            Declared ae7e02864c3264af
            Status 61438d91ac416c8f
            State 56b8b13f1cf2003e
            Diagnostic 484dfb3775eb8f8d
        "#]]
        .assert_eq(&schemas!(Declare, Declared, Status, State, Diagnostic));
    }
}
