//! build: a verified commit becomes each host's system, and a system becomes a disk.
//!
//! The chain runs `Commit` → [`Cluster`] → [`nix::Derivation`] → [`nix::System`] or [`Image`] →
//! [`Disk`], each value made only by the step before it. [`Cluster::new`] takes a commit
//! [`lock::Repository::verify`] accepted, exports infra's tree at it, opens its declaration, and
//! fetches and exports belmont at the commit the lock pins. Both trees reach the store pinned by
//! their NAR hashes, and evaluation reads them from there.
//!
//! nix reads three inputs: the two trees, and the host's input, which Rust resolves and passes as
//! TOML on standard input. One constant expression applies belmont's `lib.compose` to the input
//! and infra's tree. [`Cluster::system`] evaluates a host's system, whose toplevel's store path
//! identifies it before it is built; [`Cluster::image`] evaluates its disk image, and
//! [`Cluster::generic_image`] the image of the system that composes no host. Building an image
//! reads where its ESP sits, [`Image::stamp`] copies it with a host's credential into a [`Disk`],
//! and [`Disk::pack`] writes the disk as GCE imports one.
//!
//! # Examples
//!
//! `belmont build --with-closure`: a first host's own image, stamped with its credential.
//!
//! ```no_run
//! use std::path::Path;
//!
//! use build::Cluster;
//! use identity::{Name, Root, Seed};
//!
//! # async fn first(
//! #     cluster: &Cluster,
//! #     root: &Seed<Root>,
//! #     name: &Name,
//! # ) -> Result<(), Box<dyn std::error::Error>> {
//! let host = cluster.declaration().host(name)?;
//! let image = cluster.image(host).await?.build(Path::new("result")).await?;
//! let credential = cluster.declaration().credential(root, host)?;
//! let path = format!("{name}.raw");
//! tokio::task::spawn_blocking(move || image.stamp(&credential, path)).await??;
//! # Ok(())
//! # }
//! ```

mod cluster;
mod error;
mod image;
mod input;

pub use cluster::Cluster;
pub use error::{Error, Result};
pub use image::{Disk, Image};
