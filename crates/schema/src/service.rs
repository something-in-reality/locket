//! A failed service of a host's own system, as an event.
//!
//! systemd writes a structured record to the journal each time a unit fails, with the message id
//! [`MESSAGE`] and the process id 1. The component `nixos` follows those records and writes each
//! as a [`Failure`]. It carries the record's cursor, so after a restart the component continues
//! from the newest failure it has written: none is missed and none is written twice.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::{Event, Name, TopicName};

/// The id of the journal record that systemd writes for a unit that failed.
pub const MESSAGE: &str = "d9b373ed55a64feb8242e02dbe79a49c";

/// A unit of a host's system failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Failure {
    /// The host.
    pub host: Name,
    /// The unit, such as `postgresql.service`.
    pub unit: String,
    /// systemd's word for why, such as `exit-code`, `timeout` or `oom-kill`.
    pub result: String,
    /// The last lines the unit wrote.
    pub lines: String,
    /// The record's place in the host's journal.
    pub cursor: String,
}

impl Event for Failure {
    const TOPIC: TopicName = TopicName::from_static("locket.failure.v1");
    type Key = String;

    /// Returns `<host>/<unit>`: a topic keyed by host has the writer's host before the `/`.
    fn key(&self) -> String {
        format!("{}/{}", self.host, self.unit)
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn schemas() {
        expect![[r#"
            Failure 3be91aa0580e6525
        "#]]
        .assert_eq(&schemas!(Failure));
    }

    #[test]
    fn a_failure_is_kept_by_its_host_and_unit() {
        let failure = Failure {
            host: Name::from_static("vm"),
            unit: "postgresql.service".to_owned(),
            result: "exit-code".to_owned(),
            lines: String::new(),
            cursor: "s=1;i=2".to_owned(),
        };
        assert_eq!(failure.key(), "vm/postgresql.service");
    }
}
