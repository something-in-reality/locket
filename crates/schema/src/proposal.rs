//! A proposed deploy, as an event.
//!
//! A deploy is two steps by two callers. Whoever may write [`Proposal`]s proposes one: it names
//! the configuration, exactly, and holds nothing secret. Whoever holds the locket's key evaluates
//! that configuration themselves, reads what it changes, and signs the declaration, whose event
//! names the proposal as its cause. A signer therefore trusts nothing the proposer computed.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::{Event, TopicName};

/// A configuration that someone asks to have deployed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Proposal {
    /// The configuration as a locked flake reference, with its revision and the hash of its
    /// contents.
    pub flake: String,
    /// The serial of the declaration it was compared with. A signer refuses a proposal made
    /// before the newest declaration.
    pub after: u64,
    /// Why, in the proposer's words.
    pub message: String,
}

impl Event for Proposal {
    const TOPIC: TopicName = TopicName::from_static("locket.proposal.v1");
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
            Proposal f734db7f36454b2e
        "#]]
        .assert_eq(&schemas!(Proposal));
    }
}
