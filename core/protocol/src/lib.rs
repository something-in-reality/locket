//! What the log means.
//!
//! A running host understands records and derivations and nothing else of a declaration, so the
//! records carry everything a role's authority rests on.
//!
//! - Records, each a `log::Payload` on its own topic: a signed `locket` process appends a
//!   [`Declaration`] of the [`Topology`] and each host's [`Build`]; a builder appends a [`Deploy`]
//!   for each build it is assigned, and a darwin host builds its own; each host appends a
//!   [`Status`] of the system it runs and a [`Diagnostic`] per journal entry of locket's units;
//!   a builder and each host append [`Progress`] as a host's way to its system goes on; a host
//!   running an app appends its [`app::Entry`]s and [`app::Position`]s on the app's own topics
//!   and its [`app::Load`]; a signed process submits a [`job::Job`], and the builder that takes it appends its
//!   [`job::Run`]s.
//! - [`Topology`]: the hosts and their [`Roles`], which decide the locket's hosts, the blob
//!   providers, and the writers of `deploy` and `run` (the builders) and of `status`, `diagnostic`,
//!   `progress`, `load` and the apps' topics (every host). A signed process writes every other
//!   topic.
//! - [`admission`]: who reaches a host's endpoint and what they may do there.
//! - [`journal`]: the query of a host's journal, which its process answers from journald.
//! - [`Relay`]: the relay preset every endpoint of a locket is built with.
//! - [`process::Process`]: the configuration a host's process reads from its closure.
//! - [`persistence::Layout`]: what a NixOS system mounts and keeps, which its switch reads.
//! - [`Folds`]: the folds of the `declaration`, `deploy` and `status` topics; [`Progresses`], the
//!   `progress` topic's, apart, since it decides nothing.
//! - The decisions: methods of [`fold::Ref`] and of a `Declaration`, among them what
//!   `locket deploy` plans and reports, a host's [`Change`] and [`Phase`], their [`Outcome`],
//!   and how far its way has come. They read time only from records, so a log replays to the
//!   same decisions.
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
pub mod app;
mod closure;
mod declaration;
mod deploy;
mod diagnostic;
mod error;
pub mod fold;
pub mod job;
pub mod journal;
pub mod persistence;
mod plan;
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
pub use fold::{Deploys, Folds, Progresses, Source, Statuses};
pub use plan::{Change, Failure, Outcome, Phase};
pub use progress::{Counts, Progress, Stage, Unit};
pub use relay::Relay;
pub use semver::Version;
pub use status::Status;
pub use topology::{Role, Roles, Topology};
