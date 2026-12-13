//! The log: one ordered record of events, replicated across the `log` hosts, and the native
//! component `log` that serves it.
//!
//! A [`Record`] is stored on a topic at an [`Offset`], which is one sequence across all topics. It
//! has a key, and is stamped with its author, a [`Principal`](schema::Principal), and the log's
//! time. The newest event of a key is that key's value, and a removal is itself an event. An event
//! published without a key has the empty key.
//!
//! A server runs on each `log` host as a node of the log's Raft group; its state machine is the
//! host's events, stored in fjall. Every request goes to the leader, which proposes each append as
//! one entry, confirms each read with a quorum, and admits each request by the author's grant in
//! the declaration it follows. A [`Log`] is the handle through which one principal of any kernel
//! reaches the log.
//!
//! The logs of two kernels communicate with the protocol [`ALPN`] on the kernels' endpoints, with
//! one request per stream, sent to the host that the declaration lists. Raft RPCs, client appends,
//! appends forwarded to the leader, and subscriptions all use this protocol. The kernel that
//! accepts a stream identifies who opened it ([`Component::serve`]).
//!
//! The log has two operations, [`schema::log::Log`], which [`Log`] implements. `append` appends a
//! batch; each put that specifies a [`When`] is conditional on the newest event of its key.
//! `subscribe` reads one topic, or one key of it, from a [`Start`]: the stored events, a bookmark,
//! then each appended batch and its bookmark, as the [`Items`] of the subscription. On top of
//! these, [`schema::log::Topic`] reads and writes one of locket's topics as its event type
//! ([`Log::topic`]), and [`schema::log::Subscription`] folds a topic into a
//! [`schema::log::Table`].
//!
//! [`Component`] is the `log` component in a kernel. It follows the declaration it receives, opens
//! the store on a `log` host, and serves `locket:log` to each importer ([`add_to_linker`]).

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
pub const ALPN: &[u8] = b"locket/log/3";
