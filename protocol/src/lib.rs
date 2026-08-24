//! The wire: every format two belmont programs must agree on, and the domain
//! values those formats carry. The log's three messages, the credential a host
//! boots with, the disk layout, the names and addresses a host's units spell,
//! and the sealed placements a generation carries. One crate owns them all, so
//! a second copy has nowhere to live.
//!
//! Wire types are protobuf, package `belmont.v1`, compiled from `proto/` at
//! build time. Field numbers are never reused; the schema files state the
//! discipline and are where it is checked.
//!
//! The generated types are private. A protobuf message translates into a
//! struct of public fields nothing has checked, so what leaves this crate is
//! the parsed value: a [`Payload`] names the generated view it renders as, and
//! [`Payload::parse`] is the one way back. That is why the addresses the wire
//! carries — [`struct@Hash`], [`Rev`], [`StorePath`] — are declared here: a
//! message whose every field is parsed needs the types those fields parse
//! into.
//!
//! # Examples
//!
//! A message, the topic it binds and the content type it travels under:
//!
//! ```
//! use protocol::{Event, Head, Payload, Topic, content_type};
//!
//! let head = Event::from(Head {
//!     rev: "e4bae1bd10c9c57b2cf517953ab70060a828ee6f".parse()?,
//! });
//! assert_eq!(Event::TOPIC, Topic::Event);
//! assert_eq!(Event::TOPIC.as_str(), "event");
//! assert_eq!(
//!     content_type::<Event>(),
//!     "application/x-protobuf; type=belmont.v1.Event"
//! );
//! assert!(matches!(head, Event::Head(_)));
//! # Ok::<(), protocol::Error>(())
//! ```

mod credential;
mod error;
mod hash;
mod layout;
mod machine;
mod message;
mod pool;
mod rev;
mod sealed;
mod store;

/// The `belmont.v1` messages as the build compiled them from `proto/`.
///
/// Private: a generated struct is an unchecked view of the wire, and
/// [`Payload`] is the boundary it never crosses.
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
pub use hash::Hash;
pub use layout::{Format, Label, Layout, Partition};
pub use machine::Machine;
pub use message::{
    App, Build, Deploy, Event, Head, Line, Output, PathInfo, Payload, Refusal, Status, Stream,
    Topic, Topology, build, content_type, message_name, output, status,
};
pub use pool::Pool;
pub use rev::Rev;
pub use sealed::Sealed;
pub use store::{Digest, STORE_DIR, StorePath};
