//! The wire — every format two belmont programs must agree on: the four log
//! messages, the credential a host boots with, the disk layout, the lock, and
//! the names and addresses a member's units spell. One crate owns them all, so
//! a second copy has nowhere to live.
//!
//! Wire types are protobuf, package `belmont.v1`, compiled from `proto/` at
//! build time. Field numbers are never reused; the schema files state the
//! discipline and are where it is checked.

mod credential;
mod layout;
pub mod lock;
pub mod machine;
mod message;
pub mod pool;

/// The `belmont.v1` messages as the build compiled them from `proto/`.
mod wire {
    include!(concat!(env!("OUT_DIR"), "/belmont.v1.rs"));
}

pub use credential::{CREDENTIAL, Credential, HostRoot};
pub use layout::{ESP, Layout, POOL, Partition};
pub use lock::Lock;
pub use message::{
    BUILD, Build, CLOSURE, DEPLOY, Deploy, Outcome, PathInfo, Payload, STATUS, Status, TOPICS,
    Topology, content_type, content_type_for, message_name,
};
