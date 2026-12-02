//! The one reader of a cluster's declaration and of the owner's accounts beside it.
//!
//! A cluster is `clusters/<name>.toml`: the inputs, the roles, the defaults every host takes, and
//! the hosts, each with its `system`, the [`Machine`] that runs it (a platform, a [`Guest`] of a
//! `hypervisor`, or a [`Cloud`] host of a `project`), its [`StateVersion`], modules, users and
//! ports. Its identity derives from the root seed and the file. Reading spawns no process: it
//! parses the file, walks the declaration's directory, and seals under the root seed.
//!
//! - [`Declaration::open`] derives every id and resolves every [`Host`] of either [`Class`]: its
//!   modules, the [`protocol::process::File`]s it manages and the named secrets its modules hold,
//!   each secret rekeyed for it, its users and its machine. A darwin host builds and activates its
//!   own system.
//! - [`Membership::open`] derives a cluster's name and [`Pinned`] identity from its file alone;
//!   [`Membership::read`] reads a machine's from [`MEMBERSHIP`].
//! - [`Secret::write`] seals a plaintext under the root at its source.
//! - [`directory`] reads the declaration's directory as the store holds it.
//! - [`services`] reads `services/`, which no cluster holds.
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
pub use host::{Class, Cloud, Declared, Guest, Host, Machine, StateVersion};
pub use manifest::{CLUSTERS, hosts, lock, manifest};
pub use membership::{MEMBERSHIP, Membership, Pinned};
pub use provision::google_cloud::{Port, Protocol, Zone};
pub use secret::Secret;
pub use services::services;
pub use tree::{HOME, SECRETS, directory};
