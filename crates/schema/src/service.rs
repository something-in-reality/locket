//! A failed service of a host's own system, as an event, and that it runs again.
//!
//! systemd writes a structured record to the journal each time a unit fails, with the message id
//! [`MESSAGE`], and each time one starts, with [`STARTED`]. The component `nixos` reads the failures
//! and publishes the newest of each unit as a [`Failure`], and a last one with the result
//! [`SUCCESS`] once the unit has started again.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::{Event, Name, TopicName};

/// The id of the journal record that systemd writes for a unit that failed.
pub const MESSAGE: &str = "d9b373ed55a64feb8242e02dbe79a49c";

/// The id of the journal record that systemd writes for a unit that has started, for one that runs to
/// its end, that it has, and for one whose start is skipped, as a condition of it is not met.
pub const STARTED: &str = "39f53479d3a045ac8e11786248231fbf";

/// systemd's word for the result of a unit that did not fail.
pub const SUCCESS: &str = "success";

/// What systemd last said of a unit of a host's system that failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Failure {
    /// The host.
    pub host: Name,
    /// The unit, such as `postgresql.service`.
    pub unit: String,
    /// systemd's word for why, such as `exit-code`, `timeout` or `oom-kill`, or [`SUCCESS`] once the
    /// unit has started again.
    pub result: String,
    /// How many times it has failed since the failure before this one.
    pub times: u32,
    /// The last lines that the run that failed wrote.
    pub lines: String,
    /// The place in the host's journal of the newest failure that is published.
    pub cursor: String,
}

impl Failure {
    /// Returns whether the unit has started again, and not failed since.
    #[must_use]
    pub fn recovered(&self) -> bool {
        self.result == SUCCESS
    }
}

impl Event for Failure {
    const TOPIC: TopicName = TopicName::from_static("locket.failure.v1");
    type Key = String;

    /// Returns `<host>/<unit>`.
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
            Failure 8a55148a86e1fd6e
        "#]]
        .assert_eq(&schemas!(Failure));
    }

    #[test]
    fn a_failure_is_kept_by_its_host_and_unit() {
        let failure = Failure {
            host: Name::from_static("vm"),
            unit: "postgresql.service".to_owned(),
            result: "exit-code".to_owned(),
            times: 1,
            lines: String::new(),
            cursor: "s=1;i=2".to_owned(),
        };
        assert_eq!(failure.key(), "vm/postgresql.service");
    }
}
