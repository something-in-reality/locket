//! The one reader of a locket and of the accounts beside it.
//!
//! A locket is `locket.toml`, or `chain/<name>.toml` in a chain of several: the inputs, the
//! roles, and the hosts, each with its `system`, the [`Machine`] that runs it (a platform, a
//! [`Guest`] of a `hypervisor`, or a [`Cloud`] host of a `project` `accounts/google-cloud/`
//! declares), its [`StateVersion`], modules and users. Its identity derives from the root seed and the file. Reading spawns no process: it
//! parses the file, walks the declaration's directory, and seals under the root seed.
//!
//! - [`Locket::open`] derives every id and resolves every [`Host`] of either [`Class`]: its
//!   modules, the [`protocol::process::File`]s it manages, the secrets it may read ([`Readable`]),
//!   each rekeyed for it, its users and its machine. A darwin host builds and activates its
//!   own system.
//! - [`Membership::open`] derives a locket's name and [`Pinned`] identity from its file alone;
//!   [`Membership::read`] reads a machine's from [`MEMBERSHIP`].
//! - [`Secret::write`] seals a plaintext under the root at its source.
//! - [`directory`] reads the declaration's directory as the store holds it.
//! - [`accounts`] reads `accounts/`, which the lockets of a chain share.
//!
//! # Examples
//!
//! ```no_run
//! use identity::{Root, Seed};
//! use declaration::Locket;
//!
//! let root = Seed::<Root>::read("root.seed")?;
//! let declaration = Locket::open("infrastructure/locket.toml", &root)?;
//! # Ok::<(), declaration::Error>(())
//! ```

mod accounts;
mod app;
mod error;
mod file;
mod host;
mod locket;
mod manifest;
mod membership;
mod role;
mod secret;
mod tree;
mod unnamed;

pub use accounts::{Hosts, Previous, accounts, unopened};
pub use app::{APPS, App, AppName};
pub use error::{Error, Result};
pub use host::{Class, Cloud, Declared, Guest, Host, Machine, StateVersion};
pub use locket::Locket;
pub use manifest::{CHAIN, LOCKET, hosts, lock, lockets};
pub use membership::{MEMBERSHIP, Membership, Pinned};
pub use provision::google_cloud::Zone;
pub use role::{Definition, Role};
pub use secret::{Readable, SECRETS, Secret, unseal};
pub use tree::directory;
