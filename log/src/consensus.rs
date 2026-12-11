//! The log's Raft: its [`Types`], the [`Member`] a node is, the [`Command`] an entry carries,
//! and its [`Outcome`].

use std::fmt;
use std::io;
use std::ops::Range;

use openraft::rt::deterministic_rng::DeterministicRng;
use openraft::type_config::alias::{
    EntryOf, LogIdOf, SnapshotMetaOf, SnapshotOf, StoredMembershipOf, VoteOf,
};
use openraft_rt_tokio::TokioRuntime;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use schema::{Principal, Retention, TopicName};

use crate::event::{Offset, Put};
use crate::machine::{Machine, SnapshotFile};

openraft::declare_raft_types!(
    /// The types the log's Raft runs with: a node is a store, its id a [`Member`]; its runtime is
    /// [`Runtime`].
    pub(crate) Types:
        D = Command,
        R = Outcome,
        NodeId = Member,
        Node = openraft::EmptyNode,
        AsyncRuntime = Runtime,
);

/// The runtime of the log's Raft: tokio's, its randomness drawn from the seed its node is made
/// in (`Runtime::scope`), and from that of the task that spawns each other.
pub(crate) type Runtime = DeterministicRng<TokioRuntime>;

/// A `log` host's Raft node.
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
        /// Who appended, as the kernel names them.
        author: Principal,
        /// The time the leader chose as it proposed the entry.
        time: u64,
        /// The events.
        puts: Vec<Put>,
    },
    /// Makes `keep` what `topic` keeps, and brings the topic to it.
    Retention {
        /// The topic.
        topic: TopicName,
        /// What it keeps.
        keep: Retention,
    },
    /// Removes the events of `topic` stamped before `before`, and appends the removal of each
    /// key whose newest event is among them and holds a value, stamped as an append is.
    Expire {
        /// The topic.
        topic: TopicName,
        /// The time, in milliseconds since the Unix epoch, the events kept are stamped at or
        /// after.
        before: u64,
        /// Whom the removals are of: the `log` of the leader that proposed the entry.
        author: Principal,
        /// The time the leader chose as it proposed the entry.
        time: u64,
    },
}

impl fmt::Display for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Command::Append { author, puts, .. } => {
                write!(f, "append of {} events by {author}", puts.len())
            }
            Command::Retention { topic, keep } => write!(f, "{topic} keeps {keep:?}"),
            Command::Expire { topic, before, .. } => {
                write!(f, "expiry of {topic} before {before}")
            }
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

/// Returns a new random id from the operating system's random source: the name of a snapshot's
/// file or of its transfer, which nothing orders by.
pub(crate) fn minted() -> u128 {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).expect("the operating system's random source fills 16 bytes");
    u128::from_be_bytes(bytes)
}

/// The BLAKE3 `derive_key` context of a store's id.
const STORE: &str = "locket 2026-12-11 log store id";

/// The BLAKE3 `derive_key` context of the seed of a store's Raft node.
const RAFT: &str = "locket 2026-12-11 log raft seed";

/// Returns the id of the store made on `host` at `time`, the kernel's wall time, by the kernel of
/// seed `seed`: a store made again takes another.
pub(crate) fn store_id(seed: u64, host: &str, time: std::time::Duration) -> u128 {
    let time = time.as_nanos().to_le_bytes();
    let derived = derived(STORE, &[&seed.to_le_bytes(), host.as_bytes(), &time]);
    u128::from_le_bytes(derived[..16].try_into().expect("16 bytes"))
}

/// Returns the seed of the Raft node of `store`, made by the kernel of seed `seed`.
pub(crate) fn raft_seed(seed: u64, store: u128) -> u64 {
    let derived = derived(RAFT, &[&seed.to_le_bytes(), &store.to_le_bytes()]);
    u64::from_le_bytes(derived[..8].try_into().expect("8 bytes"))
}

/// Returns BLAKE3's `derive_key` under `context` of `parts`, each after its length.
fn derived(context: &str, parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new_derive_key(context);
    for part in parts {
        hasher.update(&(part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    hasher.finalize().into()
}
