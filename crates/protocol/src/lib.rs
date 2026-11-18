//! protocol: what the log means. A running host understands records and derivations, and nothing
//! else of a declaration, so the records carry everything a role's authority rests on.
//!
//! - The records: a `belmont` process the cluster's key signed appends a [`Declaration`] naming
//!   the cluster's [`Topology`] and the [`Build`] of each host's system, which names the host's
//!   target; a builder appends a [`Deploy`] reporting each build; each host appends a
//!   [`Status`] of the system it runs and a [`Diagnostic`] for each journal entry of belmont's
//!   units. Each is a `log::Payload` on its own topic, encoded through `identity`'s `Format`.
//! - The topology: the hosts and the [`Roles`] they hold, and what the roles decide: the hosts of
//!   the cluster, the providers of blobs, and the writers of each host's topic.
//! - Admission: one [`admission::Admission`] per host answers who reaches its endpoint and who
//!   may do what there, from the newest `Declaration`'s topology and the processes whose
//!   signature it holds; [`admission::Client`] is a `belmont` process's half.
//! - The folds, [`Deploys`] and [`Statuses`], each folded record by record with `insert`, and
//!   idempotent under redelivery. The newest `Declaration` is a fold whose state is
//!   `Option<Record<Declaration>>`.
//! - The decisions: methods of the folds and of the newest `Declaration`, which read time only
//!   from records, so a recorded log replays to the same decisions.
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

pub mod admission;
mod error;
mod fold;
mod record;
mod topology;

pub use error::{Error, Result};
pub use fold::{Deploys, Statuses};
pub use record::{Build, Declaration, Deploy, Diagnostic, Priority, Status};
pub use topology::{Role, Roles, Topology};
