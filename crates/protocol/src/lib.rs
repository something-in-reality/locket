//! protocol: what the log means. A running host understands records and nothing else of a
//! declaration, so the records carry everything a role's authority rests on.
//!
//! - The records: the operator appends a [`Declaration`] naming the published directory, the
//!   belmont it pins and the cluster's [`Topology`]; a builder appends a [`Deploy`] per host; each
//!   host appends a [`Status`]; the provisioner appends a [`Provision`]. Each is a `log::Payload`
//!   on its own topic, encoded through `identity`'s `Format`.
//! - The topology decides who writes each topic ([`log::Access`]), which endpoints a host admits,
//!   and which hosts hold blobs. A credential's bootstrap topology answers the same before the log
//!   holds a `Declaration`.
//! - The folds, one per topic: [`Newest`], [`Deploys`] and [`Statuses`], each
//!   `Default + Extend<Record<T>>` and idempotent under redelivery.
//! - The decisions: pure functions of the folds that read time only from records, so a recorded
//!   log replays to the same decisions.
//!
//! # Examples
//!
//! ```
//! use identity::Format;
//! use nix::{StorePath, System};
//! use protocol::Status;
//!
//! let toplevel: StorePath =
//!     "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-nixos-system-dev-3-26.11".parse()?;
//! let status = Status {
//!     system: System::from(toplevel),
//!     result: Ok(()),
//! };
//! assert_eq!(Status::decode(&status.encode())?, status);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod decision;
mod error;
mod fold;
mod record;
mod topology;

pub use decision::{Overview, built, keep, missing, overview, provisioned, switch};
pub use error::{Error, Result};
pub use fold::{Deploys, Newest, Statuses};
pub use record::{Declaration, Deploy, Provision, Status};
pub use topology::{App, Roles, Topology};
