//! The cluster's root of trust: the seed hierarchy, purpose keys, sealing, the boot credential,
//! and the workspace's one persisted encoding. One root [`Seed`] derives every key, level by level
//! ([`Root`], [`Cluster`], [`Host`]), each child by [`Name`]. Every seed has one ed25519 endpoint
//! key, whose public half is its [`Id`], one AES-256-SIV sealing key, and one 32-byte key per
//! purpose ([`Seed::derive_key`]). Sealing is symmetric: a seed opens what was sealed to it, so
//! whoever derives a seed opens what it opens, and authority flows down the hierarchy. A
//! [`Credential`] carries a host's seed and the ids it boots with. Every persisted value is a
//! [`Format`]: postcard after a version.
//!
//! # Examples
//!
//! A cluster seals a secret for one of its hosts, and the host opens it with the seed its
//! credential carries:
//!
//! ```
//! use identity::{Bootstrap, Credential, Names, Root, Seed};
//!
//! let root = Seed::<Root>::generate();
//! let cluster = root.child(&"dev".parse()?);
//! let host = "dev-3".parse()?;
//! let sealed = cluster.child(&host).seal(&[b"token"], b"hunter2");
//!
//! let log = cluster.child(&"dev-1".parse()?).id();
//! let names = Names { cluster: "dev".parse()?, host };
//! let bootstrap = Bootstrap { log, object: vec![], operators: vec![] };
//! let credential = Credential::new(&root, names, bootstrap);
//! assert_eq!(*credential.seed().open(&[b"token"], &sealed)?, b"hunter2");
//! # Ok::<(), identity::Error>(())
//! ```

mod credential;
mod encoding;
mod error;
#[cfg(test)]
mod fixture;
mod id;
mod level;
mod name;
mod sealed;
mod seed;

pub use credential::{Bootstrap, Credential, Names};
pub use encoding::Format;
pub use error::{Error, Result};
pub use id::Id;
pub use iroh_base::{EndpointId, SecretKey};
pub use level::{Cluster, Host, Level, Parent, Root};
pub use name::Name;
pub use sealed::Sealed;
pub use seed::Seed;
