//! build: a declaration in the store becomes each host's system, and a system becomes a disk.
//!
//! The chain runs [`lock::Declaration`] → [`Cluster`] → [`nix::Derivation`] → [`nix::System`] or
//! [`Image`], each value made only by the step before it. [`Cluster::new`] adds the infra
//! directory the declaration was read with to the store, a [`nix::Tree`], and names belmont by the
//! declaration's pin.
//!
//! nix reads the tree, the pinned belmont, and the host's [`Configuration`], which Rust resolves
//! and passes as TOML on standard input. One constant expression applies belmont's `lib.compose`
//! to the configuration and the tree, and the host's module writes the configuration's
//! `process` table into the closure for the host's process. [`Cluster::system`] evaluates a
//! host's system, whose toplevel's store path identifies it before it is built, and
//! [`Cluster::darwin_system`] a darwin host's, a [`darwin::System`]; [`Cluster::image`] evaluates
//! a host's disk image, [`Cluster::base_image`] the image of the system that composes no host,
//! and [`Cluster::boot_image`] the one a new machine for a host boots. Building an image reads where
//! its ESP sits, and [`Image::stamp`] copies it with a host's credential.
//!
//! `belmont apply` and `belmont build` evaluate through one [`Cluster`], so a system's derivation
//! is the same whichever of them evaluates it.
//!
//! # Examples
//!
//! `belmont build <host>`: a new machine's image, stamped with its credential.
//!
//! ```no_run
//! use build::Cluster;
//! use identity::{Name, Root, Seed};
//!
//! # async fn first(
//! #     cluster: &Cluster<'_>,
//! #     root: &Seed<Root>,
//! #     name: &Name,
//! #     daemon: &mut nix::Daemon,
//! # ) -> Result<(), Box<dyn std::error::Error>> {
//! let host = cluster.declaration().host(name)?;
//! let image = cluster
//!     .boot_image(host)
//!     .await?
//!     .build(daemon, std::path::Path::new("result"))
//!     .await?;
//! let credential = cluster.declaration().credential(root, host)?;
//! let path = format!("{name}.raw");
//! tokio::task::spawn_blocking(move || image.stamp(&credential, path)).await??;
//! # Ok(())
//! # }
//! ```

mod cluster;
mod configuration;
pub mod darwin;
mod error;
mod image;

pub use cluster::Cluster;
pub use configuration::Configuration;
pub use error::{Error, Result};
pub use image::Image;
