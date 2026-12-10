//! What a kernel handles and publishes.
//!
//! The kernel is the native component [`native::KERNEL`](crate::native::KERNEL), on every host. It
//! handles [`Declare`], which hands it a signed declaration, and [`Declared`], which asks for the
//! one it keeps; it publishes [`Status`], what it
//! runs, at each change and on a timer, and [`Diagnostic`], each line its components write to
//! standard error.

use std::collections::BTreeMap;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::declaration::Signed;
use crate::native::Request;
use crate::{Event, Name, TopicName};

/// Hands the kernel a signed declaration, which it applies where the locket's key signed it and
/// its serial is above the one the kernel holds. Gets `()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Declare(pub Signed);

impl Request for Declare {
    const INTERFACE: &'static str = KERNEL;
    const FUNCTION: &'static str = "declare";
    type Response = ();
}

/// Asks the kernel for the signed declaration it keeps. Gets it, or `None` where it keeps none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Declared;

impl Request for Declared {
    const INTERFACE: &'static str = KERNEL;
    const FUNCTION: &'static str = "declared";
    type Response = Option<Signed>;
}

/// `locket:kernel/kernel`: a declaration handed over, and the one kept.
const KERNEL: &str = "locket:kernel/kernel@1.0.0";

/// What a host's kernel runs.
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
}

impl Event for Status {
    const TOPIC: TopicName = TopicName::from_static("locket:status@2");
    type Key = Name;

    fn key(&self) -> Name {
        self.host.clone()
    }
}

/// Whether a component runs as the declaration states it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum State {
    /// It serves requests.
    Running,
    /// It is not loaded yet, and why.
    Waiting(String),
    /// It trapped or failed to load, and is restarted with backoff.
    Restarting(String),
    /// Its instance of an earlier statement serves requests, and the instance of the statement
    /// the declaration makes is not loaded yet, and why. It is loaded again with backoff.
    Replacing(String),
}

/// A line a component wrote to standard error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Diagnostic {
    /// The host the component runs on.
    pub host: Name,
    /// The component.
    pub component: Name,
    /// The line, with no line ending.
    pub line: String,
}

impl Event for Diagnostic {
    const TOPIC: TopicName = TopicName::from_static("locket:diagnostic@1");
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
            Declare 8fd021b5b77504b6
            Declared ae7e02864c3264af
            Status 38521e8dc4cfc7c7
            State 178a6a11b0fc9721
            Diagnostic 468167a47749db33
        "#]]
        .assert_eq(&schemas!(Declare, Declared, Status, State, Diagnostic));
    }
}
