//! declaration: the one reader of a cluster's declaration, and of the owner's accounts beside it.
//!
//! A cluster is `clusters/<name>/cluster.toml`, the declaration its owner writes, and
//! `clusters/<name>/cluster.lock`, its pinned identity and what each host was first installed
//! with: the id of the cluster, the id of the log's host, its relay, and each host's
//! [`StateVersion`]. Reading spawns no process: it parses `cluster.toml`, walks the infrastructure
//! directory, and seals under the root seed.
//!
//! [`Lock::read`] reads `cluster.lock` alone, and [`Membership::read`] a machine's membership, the
//! cluster's name and [`Pinned`] identity its system installs at [`MEMBERSHIP`]: a verb that
//! reaches a host by its name reads either.
//! [`Secret::write`] seals a plaintext under the root at its source. [`Declaration::open`] derives
//! every id, writes `cluster.lock` when it changed, and returns the [`Declaration`]: every [`Host`]
//! of either [`Class`] resolved, with the modules its imports name, the
//! [`protocol::process::File`]s they manage, each secret rekeyed under the host's seed, its users,
//! and the hypervisor it runs on as a [`Guest`]; and the infrastructure directory as the store
//! holds it, which [`directory`] reads. The declaration's topology holds every host and the
//! roles, which name NixOS hosts alone; a darwin host is a Mac belmont composes, which builds and
//! activates its own system. [`Declaration::record`] records the state version of each host new to
//! `cluster.lock`, which the caller evaluates from the cluster's pinned inputs.
//!
//! [`services`] reads `services/` at the infrastructure directory's root, which no cluster holds,
//! and opens each provider's sealed token under the root seed.
//!
//! # Examples
//!
//! ```no_run
//! use identity::{Root, Seed};
//! use declaration::Declaration;
//!
//! let root = Seed::<Root>::read("root.seed")?;
//! let declaration = Declaration::open("infrastructure/clusters/dev", &root)?;
//! # Ok::<(), declaration::Error>(())
//! ```

mod declaration;
mod error;
mod file;
mod host;
mod lock;
mod manifest;
mod membership;
mod secret;
mod services;
mod tree;

pub use declaration::Declaration;
pub use error::{Error, Result};
pub use host::{Class, Guest, Host};
pub use lock::{LOCK, Lock, Pinned, StateVersion};
pub use manifest::{CLUSTERS, MANIFEST};
pub use membership::{MEMBERSHIP, Membership};
pub use secret::Secret;
pub use services::services;
pub use tree::{HOME, directory};
