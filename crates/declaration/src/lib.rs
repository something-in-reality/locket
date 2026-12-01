//! declaration: the one reader of a cluster's declaration, and of the owner's accounts beside it.
//!
//! A cluster is `clusters/<name>.toml`, the file its owner writes: the inputs, the roles, the
//! modules and users every host takes, and the hosts, each with its `system`, the [`Machine`]
//! that runs it (a platform, a [`Guest`]'s table with `hypervisor`, or a [`Cloud`] host's table
//! with `project`), its [`StateVersion`], modules, users and ports. Its identity derives from the
//! root seed and the file. Reading spawns no process: it parses the
//! file, walks the declaration's directory, and seals under the root seed.
//!
//! [`Membership::open`] derives a cluster's name and [`Pinned`] identity from its file alone, and
//! [`Membership::read`] reads a machine's, which its system installs at [`MEMBERSHIP`]: a verb
//! that reaches a host by its name reads either.
//! [`Secret::write`] seals a plaintext under the root at its source. [`Declaration::open`] derives
//! every id and returns the [`Declaration`]: every [`Host`] of either [`Class`] resolved, with the
//! modules its imports name, the [`protocol::process::File`]s they manage, each secret rekeyed
//! under the host's seed, its users, and its machine; and the
//! declaration's directory as the store holds it, which [`directory`] reads. The declaration's
//! topology holds every host and the roles, which name NixOS hosts alone; a darwin host is a Mac
//! belmont composes, which builds and activates its own system.
//!
//! [`services`] reads `services/` at the declaration's root, which no cluster holds, and opens
//! each provider's sealed token under the root seed.
//!
//! # Examples
//!
//! ```no_run
//! use identity::{Root, Seed};
//! use declaration::Declaration;
//!
//! let root = Seed::<Root>::read("root.seed")?;
//! let declaration = Declaration::open("declaration/clusters/dev.toml", &root)?;
//! # Ok::<(), declaration::Error>(())
//! ```

mod declaration;
mod error;
mod file;
mod host;
mod manifest;
mod membership;
mod secret;
mod services;
mod tree;

pub use declaration::Declaration;
pub use error::{Error, Result};
pub use host::{Class, Cloud, Guest, Host, Machine, StateVersion};
pub use manifest::{CLUSTERS, lock, manifest};
pub use membership::{MEMBERSHIP, Membership, Pinned};
pub use provision::google_cloud::{Port, Protocol, Zone};
pub use secret::Secret;
pub use services::services;
pub use tree::{HOME, directory};
