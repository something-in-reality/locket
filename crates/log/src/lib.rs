//! log: one totally ordered store of records on one host, reached over iroh.
//!
//! Each record sits on one topic at an [`Offset`] of one sequence across every topic. The log
//! stamps each [`Record`] with its author, the endpoint that appended it, and its time, the log's
//! clock, which holds or advances from each offset to the next. A topic's records have one type,
//! a [`Payload`], which names the topic and encodes through `identity`'s `Format`.
//!
//! [`Log`] is the client, and a topic is written one way and read one way. [`Log::writer`]
//! returns a [`Writer`], whose [`Writer::append`] stores a payload at least once and returns its
//! offset; the log authorizes each append as it arrives. [`Writer::after`] makes a writer's
//! appends conditional on the topic's newest record, which the log holds them to as it stores
//! them. [`Log::fold`] folds a topic's records
//! into a value with a function, from the topic's first record, and keeps the value current. A
//! fold skips and logs a record it cannot read, of another version of its format than those this
//! build reads or failing to decode, so one record ends no reader of a log that other builds
//! append to.
//! A fold of [`Undecoded`] payloads holds every record of a topic, for the reader that shows the
//! ones it cannot read. Every wait for the log's answer has one bound, [`ANSWER`] unless
//! [`Log::timeout`] sets another or none, and [`Log::reachability`] states whether the log answers
//! the client.
//!
//! The `server` feature serves the log: [`server::Server`] is an iroh protocol handler that lets
//! every endpoint its host admits read every topic, and stores an append when the function it is
//! given answers that the append's author writes its topic. It stores each topic in a fjall
//! keyspace and holds every record, and [`server::Server::client`] reaches it in process. A
//! server's store leads the log or follows it: [`server::Server::follow`] copies every record of
//! a leader into the store at its offset, and [`server::Server::hand_over`] ends the log on the
//! leader's store and makes its follower the leader, which [`Log::reading_from`] folds through
//! while it follows.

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
