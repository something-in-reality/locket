//! lock: the one reader of a cluster's declaration.
//!
//! A cluster is `clusters/<name>/cluster.toml`, the [`Manifest`] its owner writes, and
//! `clusters/<name>/cluster.lock`, its pinned identity: the id of the cluster, the id of the log's
//! host, and its relay.
//!
//! Everything runs under the root seed. [`Secret::write`] seals a plaintext under the root at its
//! source. [`Manifest::flake`] derives the cluster's `flake.nix` from the inputs `[cluster]` and
//! the fragments its hosts import state, and has nix lock it into `flake.lock`, beside
//! `cluster.toml`; the verbs that evaluate run it, the [`Update`] they are given naming the inputs
//! nix locks again. [`Manifest::lock`] derives every id, writes `cluster.lock` when it changed,
//! and returns the [`Declaration`]: every [`Host`] of either [`Class`] resolved, with the modules
//! its imports name, the [`protocol::process::File`]s they manage, each secret rekeyed under the
//! host's seed, its users, and the hypervisor it runs on as a [`Guest`]. The declaration's
//! topology holds every NixOS host, the hosts of the cluster, and its roles; a darwin host is a
//! Mac belmont composes and activates, and is in no topology. [`directory`] reads the infra directory as the store
//! holds it.
//!
//! # Examples
//!
//! `belmont apply` opens its declaration so, with the reference of the belmont that runs:
//!
//! ```no_run
//! use identity::{Root, Seed};
//! use lock::{Manifest, Update};
//!
//! # async fn open(belmont: nix::FlakeRef) -> lock::Result<()> {
//! let root = Seed::<Root>::load("root.seed")?;
//! let mut manifest = Manifest::open("infra/clusters/dev")?;
//! manifest.flake(&belmont, &Update::default()).await?;
//! let declaration = manifest.lock(&root)?;
//! # Ok(())
//! # }
//! ```

mod declaration;
mod error;
mod file;
mod host;
mod input;
mod manifest;
mod resolution;
mod secret;
mod tree;

pub use declaration::Declaration;
pub use error::{Error, Result};
pub use host::{Class, Guest, Host};
pub use input::{InputName, Update};
pub use manifest::{CLUSTERS, Manifest};
pub use resolution::LOCK;
pub use secret::Secret;
pub use tree::directory;
