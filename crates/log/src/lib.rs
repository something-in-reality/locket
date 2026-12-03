//! One totally ordered store of records on one host, reached over iroh.
//!
//! Each record sits on one topic at an [`Offset`] of one sequence across every topic. The log
//! stamps each [`Record`] with its author, the endpoint that appended it, and the log's time,
//! which never decreases from one offset to the next. A topic's records are of one format: a
//! [`Payload`] names its own topic, and a topic named at run time takes any `identity::Format`
//! ([`Batch::put_on`], [`Log::fold_on`]).
//!
//! The log is written one way and a topic read one way:
//!
//! - [`Writer::commit`] stores a [`Batch`] of records of any topics at least once, every record or
//!   none, at consecutive offsets it returns; each record may be conditional on its topic's newest
//!   record ([`Batch::put_after`]). The log authorizes each record's topic.
//! - [`Log::fold`] folds a topic's records into a value from its first record and keeps the value
//!   current. A fold skips and logs a record this build cannot read, so one record ends no reader;
//!   a fold of [`Undecoded`] payloads holds every record.
//!
//! Every wait for the log's answer is bounded, by [`ANSWER`] unless [`Log::timeout`] sets
//! otherwise; [`Log::reachability`] states whether the log answers.
//!
//! The `server` feature serves the log: `server::Server` is an iroh protocol handler over a
//! fjall store, one keyspace per topic. A store leads the log or follows it
//! (`server::Server::follow`); `server::Server::hand_over` ends the log on the leader's store
//! and makes its successor the leader, while each replica keeps following.

mod client;
mod dial;
mod error;
mod offset;
mod protocol;
mod record;
#[cfg(feature = "server")]
pub mod server;

pub use client::{ANSWER, Batch, Log, Reachability, Writer};
pub(crate) use dial::dial;
pub use error::{Error, Result};
pub use offset::Offset;
pub use record::{Payload, Record, Undecoded};

/// How an endpoint follows the log, as the log's host answers it (`server::Server::follows`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Follower {
    /// It takes the log over: it reads the end marker once the log ends on its leader, and the
    /// leader hands the log over once it has read every record.
    Successor,
    /// It keeps a copy of the log and never reads the end marker; it follows the log's next
    /// leader once its leader stops serving it.
    Replica,
}

/// The ALPNs the log's protocol runs on, newest first: a server accepts each, and a client offers
/// each and commits batches of more than one record where the newest is served. The second is the
/// previous release's, whose clients append one record at a time.
pub const ALPNS: [&[u8]; 2] = [b"locket/log/4", b"locket/log/3"];

/// The longest topic the log takes, in bytes. A topic is 1 to this many bytes.
pub const MAX_TOPIC: usize = 249;
