//! The wire: every format two belmont programs must agree on. The log's three
//! messages, the credential a host boots with, the disk layout, and the names
//! and addresses a host's units spell. One crate owns them all, so a second
//! copy has nowhere to live.
//!
//! Wire types are protobuf, package `belmont.v1`, compiled from `proto/` at
//! build time. Field numbers are never reused; the schema files state the
//! discipline and are where it is checked.
//!
//! # Examples
//!
//! A message, the topic it binds and the content type it travels under:
//!
//! ```
//! use protocol::{Event, Head, Payload, content_type, event};
//!
//! let head = Event::from(Head { rev: "abc123".into() });
//! assert_eq!(Event::TOPIC, "event");
//! assert_eq!(
//!     content_type::<Event>(),
//!     "application/x-protobuf; type=belmont.v1.Event"
//! );
//! assert!(matches!(head.kind, Some(event::Kind::Head(_))));
//! ```

mod credential;
mod error;
mod layout;
mod machine;
mod message;
mod pool;

/// The `belmont.v1` messages as the build compiled them from `proto/`.
// prost writes this module; the lint table does not reach generated code.
#[allow(
    missing_docs,
    unreachable_pub,
    clippy::doc_markdown,
    clippy::must_use_candidate,
    clippy::trivially_copy_pass_by_ref
)]
mod wire {
    include!(concat!(env!("OUT_DIR"), "/belmont.v1.rs"));
}

pub use credential::{CREDENTIAL, Credential};
pub use error::{Error, Report, Result};
pub use layout::{Format, Label, Layout, Partition};
pub use machine::Machine;
pub use message::{
    App, Build, Deploy, End, Event, Head, Line, Output, PathInfo, Payload, Refusal, Secret, Status,
    Stream, Topology, build, content_type, event, message_name, output, status,
};
pub use pool::Pool;
