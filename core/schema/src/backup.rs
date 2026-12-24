//! `locket.backup.v1`: each backup of a host, which its job `locket-backup` writes as JSON once it has made it,
//! and the component of the host's system publishes.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::{Event, Name, TopicName};

/// The job that makes the backup of its host: a systemd service on NixOS, and a launchd daemon on a Mac.
pub const JOB: &str = "locket-backup";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Backup {
    pub host: Name,
    /// When it was made, in milliseconds since the Unix epoch.
    pub time: u64,
    /// The files that it has.
    pub files: u64,
    /// The bytes of its files.
    pub bytes: u64,
    /// The bytes that it added to the host's repository.
    pub added: u64,
    /// The bytes of the host's repository, with every backup that it keeps.
    pub size: u64,
}

impl Event for Backup {
    const TOPIC: TopicName = TopicName::from_static("locket.backup.v1");
    type Key = Name;

    fn key(&self) -> Name {
        self.host.clone()
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn schemas() {
        expect![[r#"
            Backup 6a844969b09685a3
        "#]]
        .assert_eq(&schemas!(Backup));
    }
}
