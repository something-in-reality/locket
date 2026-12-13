//! The log's Raft group: its [`Types`], the [`Member`] that identifies a node, the [`Command`] an
//! entry carries, and the [`Outcome`] of applying it.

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

use schema::log::Conflict;
use schema::{Principal, Retention, TopicName};

use crate::event::{Offset, Put};
use crate::machine::{Machine, SnapshotFile};

openraft::declare_raft_types!(
    /// The types of the log's Raft group. A node is a store and its id is a [`Member`]. The
    /// runtime is [`Runtime`].
    pub(crate) Types:
        D = Command,
        R = Outcome,
        NodeId = Member,
        Node = openraft::EmptyNode,
        AsyncRuntime = Runtime,
);

/// The runtime of the log's Raft group: tokio, with randomness drawn from the seed the node is
/// created with (`Runtime::scope`), and for every other task from the seed of the task that
/// spawns it.
pub(crate) type Runtime = DeterministicRng<TokioRuntime>;

/// A `log` host's Raft node.
pub(crate) type Raft = openraft::Raft<Types, Machine>;
/// An entry of the Raft log.
pub(crate) type Entry = EntryOf<Types>;
/// The id of an entry: the term of its leader and its index.
pub(crate) type LogId = LogIdOf<Types>;
/// A node's vote.
pub(crate) type Vote = VoteOf<Types>;
/// The membership as of an entry.
pub(crate) type Membership = StoredMembershipOf<Types>;
/// The metadata of a snapshot, describing what it covers.
pub(crate) type SnapshotMeta = SnapshotMetaOf<Types>;
/// A snapshot and its file.
pub(crate) type Snapshot = SnapshotOf<Types, SnapshotFile>;

/// A store, identified by its host and the id created with its directory.
///
/// If a store's directory is lost, the store that replaces it on the same host is a different
/// member.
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

/// The operation an entry applies to the state machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Command {
    /// Appends either all of `puts` or none, at consecutive offsets, each stamped with `time`, or
    /// with the log's time if that is later.
    Append {
        /// The author of the append, as the kernel identifies them.
        author: Principal,
        /// The time the leader chose when it proposed the entry.
        time: u64,
        /// The events.
        puts: Vec<Put>,
    },
    /// Sets the retention of `topic` to `keep`, and applies it to the topic.
    Retention {
        /// The topic.
        topic: TopicName,
        /// The retention.
        keep: Retention,
    },
    /// Removes the events of `topic` stamped before `before`, and appends a removal for each key
    /// whose newest event is among them and has a value, stamped as an append is.
    Expire {
        /// The topic.
        topic: TopicName,
        /// The cutoff, in milliseconds since the Unix epoch. The events kept are those stamped at
        /// or after it.
        before: u64,
        /// The author of the removals: the `log` of the leader that proposed the entry.
        author: Principal,
        /// The time the leader chose when it proposed the entry.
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

/// The result of applying an entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Outcome {
    /// The events of an append are at these offsets.
    Appended(Range<Offset>),
    /// The newest event of a put's key did not match the put's condition; nothing was appended.
    Conflict(Conflict),
    /// The entry contains no append.
    Applied,
}

/// Returns the postcard encoding of `value`.
pub(crate) fn encode(value: &impl Serialize) -> Vec<u8> {
    postcard::to_allocvec(value).expect("the log's types encode to postcard in memory")
}

/// Returns the value encoded in `bytes`.
///
/// # Errors
///
/// [`io::ErrorKind::InvalidData`] if `bytes` is not the postcard encoding of a `T`.
pub(crate) fn decode<T: DeserializeOwned>(bytes: &[u8]) -> io::Result<T> {
    postcard::from_bytes(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// Returns a new random id from the operating system's random source. It names a snapshot's file
/// or its transfer, and is not used for ordering.
pub(crate) fn minted() -> u128 {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).expect("the operating system's random source fills 16 bytes");
    u128::from_be_bytes(bytes)
}

/// The BLAKE3 `derive_key` context of a store's id.
const STORE: &str = "locket 2026-12-11 log store id";

/// The BLAKE3 `derive_key` context of the seed of a store's Raft node.
const RAFT: &str = "locket 2026-12-11 log raft seed";

/// Returns the id of the store created on `host` at `time`, the kernel's wall time, by the kernel
/// with seed `seed`. A store created again gets a different id.
pub(crate) fn store_id(seed: u64, host: &str, time: std::time::Duration) -> u128 {
    let time = time.as_nanos().to_le_bytes();
    let derived = derived(STORE, &[&seed.to_le_bytes(), host.as_bytes(), &time]);
    u128::from_le_bytes(derived[..16].try_into().expect("16 bytes"))
}

/// Returns the seed of the Raft node of `store`, created by the kernel with seed `seed`.
pub(crate) fn raft_seed(seed: u64, store: u128) -> u64 {
    let derived = derived(RAFT, &[&seed.to_le_bytes(), &store.to_le_bytes()]);
    u64::from_le_bytes(derived[..8].try_into().expect("8 bytes"))
}

/// Returns BLAKE3's `derive_key` of `parts` under `context`, each part prefixed by its length.
fn derived(context: &str, parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new_derive_key(context);
    for part in parts {
        hasher.update(&(part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    hasher.finalize().into()
}
