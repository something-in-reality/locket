//! The log's Raft: its [`Types`], the [`Member`] a node is, the [`Command`] an entry carries,
//! and its [`Outcome`].

use std::fmt;
use std::io;
use std::ops::Range;

use openraft::type_config::alias::{
    EntryOf, LogIdOf, SnapshotMetaOf, SnapshotOf, StoredMembershipOf, VoteOf,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::event::{Keep, Offset, Put};
use crate::machine::{Machine, SnapshotFile};
use crate::topic::Topic;

openraft::declare_raft_types!(
    /// The types the log's Raft runs with: a node is a store, its id a [`Member`].
    pub(crate) Types:
        D = Command,
        R = Outcome,
        NodeId = Member,
        Node = openraft::EmptyNode,
);

/// A store host's Raft node.
pub(crate) type Raft = openraft::Raft<Types, Machine>;
/// An entry of the Raft log.
pub(crate) type Entry = EntryOf<Types>;
/// An entry's id: its leader's term and its index.
pub(crate) type LogId = LogIdOf<Types>;
/// A node's vote.
pub(crate) type Vote = VoteOf<Types>;
/// The membership as of an entry.
pub(crate) type Membership = StoredMembershipOf<Types>;
/// What a snapshot covers.
pub(crate) type SnapshotMeta = SnapshotMetaOf<Types>;
/// A snapshot and its file.
pub(crate) type Snapshot = SnapshotOf<Types, SnapshotFile>;

/// A store: its host, and the id made when its directory was created.
///
/// A store whose directory is lost returns under its host as another member.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub(crate) struct Member {
    /// The host's name.
    pub(crate) host: String,
    /// The store's id.
    pub(crate) store: u128,
}

impl fmt::Display for Member {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{:032x}", self.host, self.store)
    }
}

/// What an entry asks of the state machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Command {
    /// Appends `puts`, every one or none, at consecutive offsets, each stamped with `time` or the
    /// log's time where that is later.
    Append {
        /// The host the author appended from.
        host: String,
        /// Who appended.
        author: String,
        /// The time the leader chose as it proposed the entry.
        time: u64,
        /// The events.
        puts: Vec<Put>,
    },
    /// Makes `keep` what `topic` keeps, and brings the topic to it.
    Keep {
        /// The topic.
        topic: Topic,
        /// What it keeps.
        keep: Keep,
    },
    /// Removes the events of `topic` stamped before `before`.
    Expire {
        /// The topic.
        topic: Topic,
        /// The time, in milliseconds since the Unix epoch, the events kept are stamped at or
        /// after.
        before: u64,
    },
}

impl fmt::Display for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Command::Append {
                host, author, puts, ..
            } => write!(f, "append of {} events by {author} on {host}", puts.len()),
            Command::Keep { topic, keep } => write!(f, "{topic} keeps {keep:?}"),
            Command::Expire { topic, before } => write!(f, "expiry of {topic} before {before}"),
        }
    }
}

/// What applying an entry did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Outcome {
    /// An append's events are at these offsets.
    Appended(Range<Offset>),
    /// An append's put at `index` found its key's newest event at `newest`; nothing was appended.
    Conflict {
        /// The put whose condition failed.
        index: usize,
        /// The offset of the key's newest event.
        newest: Option<Offset>,
    },
    /// The entry holds no append.
    Applied,
}

/// Returns the postcard encoding of `value`.
pub(crate) fn encode(value: &impl Serialize) -> Vec<u8> {
    postcard::to_allocvec(value).expect("the log's types encode to postcard in memory")
}

/// Returns the value `bytes` encodes.
///
/// # Errors
///
/// [`io::ErrorKind::InvalidData`] if `bytes` is not the postcard encoding of a `T`.
pub(crate) fn decode<T: DeserializeOwned>(bytes: &[u8]) -> io::Result<T> {
    postcard::from_bytes(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// Returns a new random id from the operating system's random source.
pub(crate) fn minted() -> u128 {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).expect("the operating system's random source fills 16 bytes");
    u128::from_be_bytes(bytes)
}
