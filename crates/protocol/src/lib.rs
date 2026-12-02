//! What the log means.
//!
//! A running host understands records and derivations and nothing else of a declaration, so the
//! records carry everything a role's authority rests on.
//!
//! - Records, each a `log::Payload` on its own topic: a signed `belmont` process appends a
//!   [`Declaration`] of the [`Topology`] and each host's [`Build`]; a builder appends a [`Deploy`]
//!   for each build it is assigned, and a darwin host builds its own; each host appends a
//!   [`Status`] of the system it runs and a [`Diagnostic`] per journal entry of belmont's units.
//! - [`Topology`]: the hosts and their [`Roles`], which decide the cluster's hosts, the blob
//!   providers, and the writers of `deploy` (the builders) and of `status` and `diagnostic` (every
//!   host). A signed process writes every other topic.
//! - [`admission`]: who reaches a host's endpoint and what they may do there.
//! - [`Relay`]: the relay preset every endpoint of a cluster is built with.
//! - [`process::Process`]: the configuration a host's process reads from its closure.
//! - [`Folds`]: the folds of the `declaration`, `deploy` and `status` topics.
//! - The decisions: methods of [`fold::Ref`] and of a `Declaration`, among them what
//!   `belmont apply` plans and reports, a host's [`Change`] and [`Progress`], and their
//!   [`Outcome`]. They read time only from records, so a log replays to the same decisions.
//!
//! # Examples
//!
//! ```
//! use identity::Format;
//! use protocol::Status;
//!
//! # let system = nix::test_utils::system(
//! #     "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-nixos-system-dev-3-26.11".parse()?,
//! # );
//! let status = Status::new(system, Ok(()));
//! assert_eq!(Status::decode(&status.encode())?, status);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

pub mod admission;
mod closure;
mod declaration;
mod deploy;
mod diagnostic;
mod error;
pub mod fold;
pub mod process;
mod progress;
mod relay;
mod status;
mod topology;

pub use closure::Closure;
pub use declaration::{Build, Declaration, Declarations};
pub use deploy::Deploy;
pub use diagnostic::{Diagnostic, Priority};
pub use error::{Error, Result};
pub use fold::{Deploys, Folds, Source, Statuses};
pub use progress::{Change, Failure, Outcome, Progress};
pub use relay::Relay;
pub use semver::Version;
pub use status::Status;
pub use topology::{Role, Roles, Topology};
