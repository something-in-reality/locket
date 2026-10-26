//! lock: the one reader of what an operator declares, and the boundary between git and belmont.
//!
//! A cluster is `clusters/<name>/cluster.toml`, the [`Manifest`] an operator writes, and
//! `clusters/<name>/cluster.lock`, the [`Lock`] of its resolutions: the belmont commit, the
//! nixpkgs pin, and the ids of the cluster, its hosts and their services. [`Declaration::open`]
//! reads both, holds them to each other, and resolves every [`Host`]: the modules and packages its
//! selections name, the [`placement::File`]s they place, and the [`role::Service`] it runs for
//! each [`role::Role`] it holds. The [`role::Topology`] and each host's credential derive from the
//! result.
//!
//! Authoring runs under the root seed. [`Intake::write`] seals a plaintext under the root at its
//! source; [`Manifest::lock`] opens each intake and seals one copy per receiving host, derives the
//! read keys and seals them to every builder host, derives every id and writes `cluster.lock`.
//! [`Repository::commit`] commits the working tree as `git add -A` would, signed by the root in
//! git's SSH signature format, and [`Repository::push`] pushes it over SSH.
//!
//! The builder fetches with a read key ([`Repository::fetch`]), and [`Repository::verify`]
//! accepts a head as a [`Commit`] when the root signed it and it descends from the commit last
//! deployed. [`Commit::belmont`] follows its lock to the belmont commit it pins, and
//! [`Commit::export`] writes a commit's tree to a directory. russh carries git's protocol for gix
//! in process, with keys held in memory.
//!
//! # Examples
//!
//! The operator's `belmont lock`:
//!
//! ```no_run
//! use identity::{Root, Seed};
//! use lock::{Lock, Manifest, Nixpkgs, Repository};
//!
//! # async fn lock(belmont: lock::ObjectId) -> lock::Result<()> {
//! let root = Seed::<Root>::load("root.seed")?;
//! let manifest = Manifest::open("clusters/dev")?;
//! let nixpkgs = match Lock::read("clusters/dev")? {
//!     Some(lock) if lock.nixpkgs().branch == manifest.nixpkgs() => lock.nixpkgs().clone(),
//!     _ => Nixpkgs::resolve(manifest.nixpkgs()).await?,
//! };
//! let declaration = manifest.lock(&root, belmont, nixpkgs)?;
//! let repository = Repository::discover("clusters/dev")?;
//! repository.commit(&root, "lock")?;
//! repository.push(&declaration.repositories().infra, &root).await?;
//! # Ok(())
//! # }
//! ```

mod declaration;
mod error;
mod git;
mod host;
mod intake;
mod manifest;
pub mod placement;
mod remote;
mod resolution;
pub mod role;
mod tree;

pub use declaration::Declaration;
pub use error::{Error, RemoteError, Result};
pub use git::{Commit, Repository, Revision};
pub use gix::ObjectId;
pub use host::{Cloud, Gcp, Host, Location, UserName};
pub use intake::Intake;
pub use manifest::{CLUSTERS, Manifest};
pub use remote::{Remote, Repositories};
pub use resolution::{Lock, Nixpkgs};
