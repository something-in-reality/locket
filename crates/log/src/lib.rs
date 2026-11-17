//! log: one totally ordered store of records on one host, reached over iroh.
//!
//! Each record sits on one topic at an [`Offset`] of one sequence across every topic. The log
//! stamps each [`Record`] with its author, the endpoint whose writer appended it, and its time, the
//! log's clock, which holds or advances from each offset to the next. A topic's records have one
//! type, a [`Payload`], which names the topic and encodes through `identity`'s `Format`.
//!
//! [`Log`] is the client. [`Log::writer`] opens a [`Writer`], the capability to append to one
//! topic, which the log authorizes once, as it opens; [`Writer::append`] stores a payload at least
//! once and returns its offset. [`Log::subscribe`] yields a topic's records from an offset, the
//! history then live records, and [`Log::fold`] keeps a value of a topic current.
//! [`Log::history`] and [`Log::follow`] read a topic named at run time, its payloads as stored,
//! and [`Log::open`] opens a writer of one, its payloads appended as given.
//!
//! A subscription and a fold skip a record whose payload is a newer version of its format than
//! this build reads, so a reader keeps following a log that newer writers append to.
//!
//! The `server` feature serves the log: [`server::Server`] is an iroh protocol handler that lets
//! every endpoint its host admits read every topic, and opens a writer only for the writers an
//! [`Access`] table names, of a topic or of a prefix of it. The table is replaced as the log runs. It stores each topic in a fjall keyspace and holds every record, and
//! [`server::Server::client`] reaches it in process.

mod access;
mod client;
mod error;
mod offset;
mod protocol;
mod record;
#[cfg(feature = "server")]
pub mod server;

pub use access::Access;
pub use client::{Log, Writer};
pub use error::{Error, Result};
pub use offset::Offset;
pub use record::{Payload, Record};

/// The ALPN the log's protocol runs on.
pub const ALPN: &[u8] = b"belmont/log/1";
