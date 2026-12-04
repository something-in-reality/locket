//! The reader of a locket's files: the locket's file, the tree beside it, and its secrets.
//!
//! [`Locket::open`] reads `locket.toml`, or `chain/<name>.toml` in a chain, with the directory it
//! sits in, and resolves every [`Host`] under the key: the parts it takes, the [`File`]s it
//! manages in its users' homes, and each secret it may read ([`Readable`]), rekeyed under its
//! seed ([`RekeyedSecret`]). Reading parses, walks the directory and seals; it spawns no process.
//!
//! - [`Membership`] is the locket a machine belongs to: [`Membership::open`] derives it from a
//!   locket's file alone, [`Membership::read`] reads a machine's from [`MEMBERSHIP`].
//! - [`Secret`] is a sealed file at its source; [`Secret::write`] seals one.
//! - [`Accounts`] hands `accounts/` over whole to the module that holds the locket's accounts,
//!   and opens a sealed file there.
//! - [`directory`] reads a directory as nix's store models it, less what its ignore files exclude.
//! - [`Locket::unnamed`] lists each entry of `modules/` and `users/` that nothing names.
//!
//! The grammar of the files is `CLAUDE.md`'s "The locket's files".
//!
//! # Examples
//!
//! ```no_run
//! use identity::{Root, Seed};
//! use declaration::Locket;
//!
//! let root = Seed::<Root>::read("root.seed")?;
//! let locket = Locket::open("infrastructure/locket.toml", &root)?;
//! # Ok::<(), declaration::Error>(())
//! ```

mod accounts;
mod error;
mod file;
mod host;
mod locket;
mod manifest;
mod membership;
mod secret;
mod tree;
mod unnamed;

pub use accounts::{ACCOUNTS, Accounts};
pub use error::{Error, Result};
pub use file::{File, RelativePath};
pub use host::{Class, Host, StateVersion};
pub use locket::Locket;
pub use manifest::{CHAIN, LOCKET, chained, lock, lockets};
pub use membership::{MEMBERSHIP, Membership, Pinned};
pub use secret::{Readable, RekeyedSecret, SECRETS, Secret, SecretName, unseal};
pub use tree::directory;
