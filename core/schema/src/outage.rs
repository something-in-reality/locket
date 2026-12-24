//! A time in which the database took no event, as an event that it appends once it is over.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::{Event, TopicName};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Outage {
    /// When it began, in milliseconds since the Unix epoch.
    pub since: u64,
    /// When it was over.
    pub until: u64,
    /// What it began with, and in which storage.
    pub why: String,
}

impl Event for Outage {
    const TOPIC: TopicName = TopicName::from_static("locket.outage.v1");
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
            Outage dd085cba1aa93a59
        "#]]
        .assert_eq(&schemas!(Outage));
    }
}
