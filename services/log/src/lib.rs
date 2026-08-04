//! The log service — durable truth: the client that reaches the broker, the
//! fold every reader of the log is, and (in `nix/`) the module that runs the
//! broker. Payloads are `belmont.v1` messages named by their content type.
//!
//! The broker is adapted on the host that runs it: a log host's own daemon
//! uses the loopback socket ([`LOCAL`]); every other host uses the same wire
//! over the mesh on [`ALPN`], which the log host bridges to that socket.

mod client;
pub mod credential;
#[cfg(feature = "fixture")]
pub mod fixture;
mod fold;
mod mesh;

pub use client::{ALPN, At, Cursor, Event, LOCAL, Log, STREAM};
pub use credential::ROOT_USER;
pub use fold::{Fact, Fold, Trigger};
