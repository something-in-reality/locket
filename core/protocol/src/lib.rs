//! The core's records, and what they decide.
//!
//! A running host understands records and derivations and nothing else of a declaration, so the
//! records carry everything a principal's authority rests on.
//!
//! - Records, each a `log::Payload` on a core topic ([`TOPICS`]): an operator appends a
//!   [`Declaration`] of the [`Topology`], with its units and their [`Grant`]s, and each host's
//!   [`Build`]; a builder appends a [`Deploy`] for each build it is assigned, and a darwin host
//!   builds its own; each host appends a [`Status`] of the system it runs and a [`Diagnostic`] per
//!   journal entry of locket's units; a builder and each host append [`Progress`] as a host's way
//!   to its system goes on; an operator submits a [`job::Job`], and the builder that takes it
//!   appends its [`job::Run`]s.
//! - [`admission`]: who may do what in the locket, a pure function of the newest `Declaration` and
//!   the operators' signatures ([`admission::Admission`]), and the handshake that admits an
//!   operator.
//! - [`journal`]: the query of a host's journal, which its agent answers from journald.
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
mod closure;
mod declaration;
mod deploy;
mod diagnostic;
mod error;
pub mod fold;
mod grant;
pub mod job;
pub mod journal;
pub mod persistence;
mod plan;
mod progress;
mod status;
mod topology;

use log::{Payload as _, Topic};

pub use closure::Closure;
pub use declaration::{Build, Declaration, Declarations};
pub use deploy::Deploy;
pub use diagnostic::{Diagnostic, Priority};
pub use error::{Error, Result};
pub use fold::{Deploys, Folds, Progresses, Source, Statuses};
pub use grant::{Grant, Unit};
pub use log::Prefix;
pub use plan::{Change, Failure, Outcome, Phase};
pub use progress::{Counts, Progress, Stage};
pub use semver::Version;
pub use status::Status;
pub use topology::{Role, Roles, Topology};

/// The prefix a store host and a builder tag the closures of builds under: the `deploy` topic's
/// path, which no unit is granted, so no unit's tag replaces it.
pub const CLOSURES: Prefix = Prefix::from_static("deploy");

/// The prefix a builder tags each job's outputs and build log under: the `run` topic's path.
pub const RUNS: Prefix = Prefix::from_static("run");

/// The core's topics, each a single name whose records are this crate's, and which no unit is
/// granted for appending.
pub const TOPICS: [Topic; 7] = [
    Declaration::TOPIC,
    Deploy::TOPIC,
    Status::TOPIC,
    Progress::TOPIC,
    Diagnostic::TOPIC,
    job::Job::TOPIC,
    job::Run::TOPIC,
];
