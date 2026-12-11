//! The log: one ordered record of events, replicated across the `log` hosts, and the native
//! component `log` that serves it.
//!
//! A [`Record`] is on a topic at an [`Offset`], one sequence across every topic, with a key,
//! stamped with its author, a [`Principal`](schema::Principal), and the log's time. A key's newest
//! event is its value, and a removal is an event. An event published with no key is the event of
//! the empty key.
//!
//! A server runs on each `log` host: a node of the log's Raft, whose state machine is the
//! host's events in fjall. Every request goes to the leader, which proposes each append as one
//! entry and confirms each read with a quorum, and admits each by the author's grant in the
//! declaration it follows. A [`Log`] is the log as one principal of any kernel reaches it.
//!
//! The logs of two kernels speak the protocol [`ALPN`] on the kernels' endpoints: one request
//! per stream, to the host the declaration lists. A Raft RPC, a client's append, an append
//! forwarded to the leader and a subscription all go so. The kernel that accepts a stream names
//! who opened it ([`Component::serve`]).
//!
//! The log has two verbs, [`schema::log::Log`], which [`Log`] implements. `append` appends a
//! batch, each put conditional on its key's newest event where it states [`When`]. `subscribe`
//! reads one topic, or one key of it, from a [`Start`]: the events it holds, a bookmark, then
//! each batch appended and its bookmark, as the [`Items`] of the subscription. Over them,
//! [`schema::log::Topic`] reads and writes one of locket's topics as its event's type
//! ([`Log::topic`]), and [`schema::log::Subscription`] folds a topic into a
//! [`schema::log::Table`].
//!
//! [`Component`] is `log` in a kernel: it follows the declaration it is told, opens the store on
//! a `log` host, and serves `locket:log` to each importer ([`add_to_linker`]).

mod client;
mod consensus;
mod entries;
mod error;
mod event;
mod machine;
mod native;
mod network;
mod server;
mod wire;

pub use crate::client::{Items, Log};
pub use crate::error::{Error, Result};
pub use crate::event::{Offset, Put, Record, When};
pub use crate::native::{Component, View, add_to_linker};
pub use schema::log::{Conflict, Start};

/// The ALPN of the protocol between the logs of two kernels.
pub const ALPN: &[u8] = b"locket/log/2";
