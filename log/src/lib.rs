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
//! per stream, to the host the declaration lists. A Raft RPC, a client's operation and an
//! operation forwarded to the leader all go so. The kernel that accepts a stream names who
//! opened it ([`Component::serve`]).
//!
//! A topic is read one way, [`Log::subscribe`]: the events it holds, then [`Item::Live`], then
//! each as it is appended. [`Log::table`] folds it to each key's newest event, kept current, and
//! [`Topic`] reads and writes one of locket's topics as its event's type.
//!
//! [`Component`] is `log` in a kernel: it follows the declaration it is told, opens the store on
//! a `log` host, and serves `locket:keyvalue` to each importer ([`add_to_linker`]). [`tell`] tells
//! a watcher an event through its export `locket:keyvalue/watcher`.

mod client;
mod consensus;
mod entries;
mod error;
mod event;
mod machine;
mod native;
mod network;
mod server;
mod table;
mod wire;

pub use crate::client::Log;
pub use crate::error::{Error, Result};
pub use crate::event::{Offset, Put, Record, When};
pub use crate::native::{Component, Context, View, add_to_linker, tell};
pub use crate::table::{Item, Table, Topic};

/// Returns the wait after the `failures`th failure in a row: `first`, doubled with each failure
/// after the first, up to `longest`.
pub(crate) fn backoff(
    first: std::time::Duration,
    longest: std::time::Duration,
    failures: u32,
) -> std::time::Duration {
    use backon::BackoffBuilder as _;
    let waits = backon::ExponentialBuilder::new()
        .with_min_delay(first)
        .with_max_delay(longest)
        .without_max_times()
        .build();
    let failures = usize::try_from(failures).unwrap_or(usize::MAX);
    waits
        .into_iter()
        .nth(failures.saturating_sub(1))
        .unwrap_or(longest)
}

/// The ALPN of the protocol between the logs of two kernels.
pub const ALPN: &[u8] = b"locket/log/1";
