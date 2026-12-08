//! `locket:kernel@1`, `locket:status@1` and `locket:diagnostic@1`: a kernel's own package, and
//! what it publishes.
//!
//! The kernel is the native component [`native::KERNEL`](crate::native::KERNEL), on every host.
//! It handles [`Declare`], which hands it a signed declaration; it publishes [`Status`], what it
//! runs, at each change and on a timer, and [`Diagnostic`], each line its components write to
//! standard error.

use std::collections::BTreeMap;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::declaration::Signed;
use crate::{Event, Package, Request};

/// Hands the kernel a signed declaration, which it applies where the locket's key signed it and
/// its serial is above the one the kernel holds. Gets `()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Declare(pub Signed);

impl Package for Declare {
    const NAME: &'static str = "locket:kernel@1";
}

impl Request for Declare {
    type Response = ();
    type Package = Self;
}

/// What a host's kernel runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Status {
    /// The host's name.
    pub host: String,
    /// The kernel's version.
    pub version: String,
    /// The serial of the declaration it applies; `None` where it holds none.
    pub serial: Option<u64>,
    /// Each component the declaration places on the host, by name.
    pub components: BTreeMap<String, State>,
}

impl Event for Status {
    const TOPIC: &'static str = "locket:status@1";
    type Key = String;

    fn key(&self) -> String {
        self.host.clone()
    }
}

/// Whether a component runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum State {
    /// It serves requests.
    Running,
    /// It is not loaded yet, and why: its blob is awaited.
    Waiting(String),
    /// It trapped or failed to load, and is restarted with backoff.
    Restarting(String),
}

/// A line a component wrote to standard error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Diagnostic {
    /// The host the component runs on.
    pub host: String,
    /// The component.
    pub component: String,
    /// The line, with no line ending.
    pub line: String,
}

impl Event for Diagnostic {
    const TOPIC: &'static str = "locket:diagnostic@1";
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
            Status 19631431df8dbee9
            State 3c56316c0d52db97
            Diagnostic 468167a47749db33
        "#]].assert_eq(&schemas!(Declare, Status, State, Diagnostic));
    }
}
