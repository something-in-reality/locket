//! One totally ordered store of records on one host, reached over iroh.
//!
//! Each record sits on one topic at an [`Offset`] of one sequence across every topic. The log
//! stamps each [`Record`] with its author, the endpoint that appended it, and the log's time,
//! which never decreases from one offset to the next. A topic's records are one [`Payload`] type.
//!
//! A topic is written one way and read one way:
//!
//! - [`Writer::append`] stores a payload at least once and returns its offset; the log
//!   authorizes each append as it arrives. [`Writer::after`] makes appends conditional on the
//!   topic's newest record.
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
//! and makes its follower the leader.

mod client;
mod error;
mod offset;
mod protocol;
mod record;
#[cfg(feature = "server")]
pub mod server;

pub use client::{ANSWER, Log, Reachability, Writer};
pub use error::{Error, Result};
pub use offset::Offset;
pub use record::{Payload, Record, Undecoded};

/// The ALPN the log's protocol runs on.
pub const ALPN: &[u8] = b"belmont/log/3";

/// The longest topic the log takes, in bytes. A topic is 1 to this many bytes.
pub const MAX_TOPIC: usize = 249;
