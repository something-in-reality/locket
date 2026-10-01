//! lock: the one reader of what an operator declares, and the boundary between git and belmont.
//!
//! A cluster is `clusters/<name>/cluster.toml`, the [`Manifest`] an operator writes, and
//! `clusters/<name>/cluster.lock`, the [`Lock`] of its resolutions: the belmont revision, the
//! nixpkgs pin, and the ids of the cluster, its hosts and their services. [`Declaration::open`]
//! reads both, holds them to each other, and resolves every [`Host`]: the modules and packages its
//! selections name, the [`File`]s they place, and the [`Roles`] it holds. The [`Topology`] and
//! each host's credential derive from the result.
//!
//! Authoring is a seed moment. [`Repository::secret`] seals a plaintext under the root as an
//! intake file; [`Manifest::lock`] opens each intake and seals one copy per receiving host,
//! derives the read keys and seals them to every builder host, derives every id and writes
//! `cluster.lock`. [`Repository::commit`] commits the working tree as `git add -A` would, signed by
//! the root in git's SSH signature format, and [`Repository::push`] pushes it over SSH.
//!
//! The builder fetches with a read key ([`Repository::fetch`]) and accepts a head only if the root
//! signed it and it descends from the revision last deployed ([`Repository::verify`]), then
//! writes the commit's tree to a directory ([`Repository::export`]). russh carries git's protocol
//! for gix in process, with keys held in memory.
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
//! let previous = match Lock::open("clusters/dev") {
//!     Ok(lock) => Some(lock),
//!     Err(lock::Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => None,
//!     Err(error) => return Err(error),
//! };
//! let nixpkgs = match previous {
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
mod manifest;
mod placement;
mod remote;
mod resolution;
mod role;
mod tree;

pub use declaration::Declaration;
pub use error::{Error, Result};
pub use git::{Repository, Revision};
pub use gix::ObjectId;
pub use host::{Host, Location, Provider};
pub use manifest::Manifest;
pub use placement::{Content, Directory, File, SealedCopy};
pub use remote::{Remote, Repositories};
pub use resolution::{Lock, Nixpkgs};
pub use role::{Builder, Log, Object, Role, Roles, Topology};
