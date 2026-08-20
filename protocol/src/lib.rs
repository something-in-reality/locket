//! The wire — every format two belmont programs must agree on: the log's
//! three messages, the credential a host boots with, the disk layout, and the
//! names and addresses a host's units spell. One crate owns them all, so a
//! second copy has nowhere to live.
//!
//! Wire types are protobuf, package `belmont.v1`, compiled from `proto/` at
//! build time. Field numbers are never reused; the schema files state the
//! discipline and are where it is checked.

mod credential;
mod layout;
mod message;
pub mod pool;
pub mod sockets;

/// The `belmont.v1` messages as the build compiled them from `proto/`.
mod wire {
    include!(concat!(env!("OUT_DIR"), "/belmont.v1.rs"));
}

pub use credential::{CREDENTIAL, Credential};
pub use layout::{Format, Label, Layout, Partition};
pub use message::{
    App, Build, Deploy, End, Event, Head, Line, Outcome, Output, PathInfo, Payload, Refusal,
    Secret, Status, Stream, Topology, build, content_type, event, message_name, output,
};
