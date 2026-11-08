//! A recorded log, replayed: each topic's records in the log's order, as the folds hold them, and
//! the decisions each role takes over them. The log is `tests/replay/log.toml`.

use std::collections::BTreeSet;

use identity::{EndpointId, Host, Id};
use jiff::Timestamp;
use lock::ObjectId;
use log::{Offset, Record};
use nix::{StorePath, System};
use object::Closure;
use protocol::{Deploy, Status};
use serde::Deserialize;

/// The recorded log.
const RECORDED: &str = include_str!("../tests/replay/log.toml");

/// The recorded log: its `deploy` and `status` records, and the decisions they replay to.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Replay {
    deploy: Vec<RecordedDeploy>,
    status: Vec<RecordedStatus>,
    pub(crate) decisions: Decisions,
}

/// A `deploy` record, its payload's fields beside the record's.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordedDeploy {
    offset: u64,
    time: Timestamp,
    author: EndpointId,
    host: Id<Host>,
    commit: String,
    system: StorePath,
    closure: Closure,
}

/// A `status` record, its payload's fields beside the record's, and the error a failed switch
/// reports.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordedStatus {
    offset: u64,
    time: Timestamp,
    author: EndpointId,
    system: StorePath,
    error: Option<String>,
}

/// What the roles decide over the recorded log.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Decisions {
    /// The closures the blob store keeps.
    pub(crate) keep: BTreeSet<Closure>,
    /// Whether each evaluated system moved, for the builder.
    pub(crate) changed: Vec<Evaluation>,
}

/// One of the builder's decisions: whether `out_path`, an evaluated system, moved `host`'s.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Evaluation {
    pub(crate) host: Id<Host>,
    pub(crate) out_path: StorePath,
    pub(crate) changed: bool,
}

impl Replay {
    /// Reads the recorded log.
    pub(crate) fn read() -> Replay {
        toml::from_str(RECORDED).expect("the recorded log")
    }

    /// Returns the `deploy` records, as the fold holds them.
    pub(crate) fn deploys(&self) -> Vec<Record<Deploy>> {
        self.deploy
            .iter()
            .map(|recorded| Record {
                offset: Offset::from(recorded.offset),
                time: recorded.time,
                author: recorded.author,
                payload: Deploy {
                    host: recorded.host,
                    commit: ObjectId::from_hex(recorded.commit.as_bytes()).expect("a commit"),
                    system: System::from(recorded.system.clone()),
                    closure: recorded.closure,
                },
            })
            .collect()
    }

    /// Returns the `status` records, as the fold holds them.
    pub(crate) fn statuses(&self) -> Vec<Record<Status>> {
        self.status
            .iter()
            .map(|recorded| Record {
                offset: Offset::from(recorded.offset),
                time: recorded.time,
                author: recorded.author,
                payload: Status {
                    system: System::from(recorded.system.clone()),
                    result: recorded.error.clone().map_or(Ok(()), Err),
                },
            })
            .collect()
    }
}
