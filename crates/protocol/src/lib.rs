//! protocol: what the log means. A running host understands records and derivations, and nothing
//! else of a declaration, so the records carry everything a role's authority rests on.
//!
//! - The records: a `belmont` process the cluster's key signed appends a [`Declaration`] naming
//!   the cluster's [`Topology`] and the [`Build`] of each host's system, which names the host's
//!   target; a builder appends a [`Deploy`] reporting each build; each host appends a
//!   [`Status`] of the system it runs and a [`Diagnostic`] for each journal entry of belmont's
//!   units. Each is a `log::Payload` on its own topic, encoded through `identity`'s `Format`, in
//!   a module of its own.
//! - The topology: the hosts and the [`Roles`] they hold, and what the roles decide: the hosts of
//!   the cluster, the providers of blobs, and the writers of the hosts' own records: `deploy`, by
//!   the builders, and `status` and `diagnostic`, by every host. Every other topic, `declaration`
//!   among them, is written by a signed process and by the hosts the topology states for its
//!   [`Topic`]; a declaration states none for `declaration`. A topic defined outside this crate
//!   is therefore written through a host's log with no change here.
//! - Admission: one [`admission::Admission`] per host answers who reaches its endpoint and who
//!   may do what there, from the newest `Declaration`'s topology and the processes whose
//!   signature it holds; [`admission::Client`] is a `belmont` process's half.
//! - The relay: [`Relay`], the preset every endpoint of a cluster is built with, from the relay
//!   the cluster declares or n0's.
//! - The process's configuration: [`process::Process`], what a host's process reads of its closure,
//!   which `build` writes and the process reads.
//! - The folds, [`Deploys`] and [`Statuses`], each folded record by record with `insert`, and
//!   idempotent under redelivery. The newest `Declaration` is the fold
//!   [`Declarations`], folded with [`Declaration::newest`].
//! - The decisions: methods of [`Folds`], the view of the folds with the newest `Declaration`,
//!   and of a `Declaration`, among them what `belmont apply` plans and reports, a host's
//!   [`Change`] and [`Progress`] and the [`Outcome`] of them all, which read time only from
//!   records, so a recorded log replays to the same decisions.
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
mod fold;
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
pub use fold::{Deploys, Folds, Statuses};
pub use progress::{Change, Failure, Outcome, Progress};
pub use relay::Relay;
pub use semver::Version;
pub use status::Status;
pub use topology::{Role, Roles, Topic, Topology};

/// Returns the version of this belmont: the workspace's, which every crate of a build shares, and
/// which a host's process reports in its [`Status`].
///
/// # Panics
///
/// Never: cargo refuses a package version that is not a semantic version.
#[must_use]
pub fn version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("cargo's package version is a semver")
}
