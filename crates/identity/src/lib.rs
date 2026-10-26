//! The cluster's root of trust: the seed hierarchy, sealing, signing, the boot credential, and the
//! workspace's one persisted encoding. One root [`Seed`] derives every key, level by level
//! ([`Root`], [`Cluster`], [`Host`], [`Service`]), each child by [`Name`], and every seed has one
//! ed25519 endpoint key, whose public half is its [`Id`], and one AES-256-SIV sealing key. Sealing
//! is symmetric: a seed opens what was sealed to it, so whoever derives a seed opens what it opens,
//! and authority flows down the hierarchy. The root signs in OpenSSH's SSHSIG format and its id
//! verifies, and the root derives a [`ReadKey`] per repository. A [`Credential`] carries a host's
//! seed and the ids it boots with. Every persisted value is a [`Format`]: postcard after a version.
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
//! let log = cluster.child(&"dev-1".parse()?).child(&"log".parse()?).id();
//! let names = Names { cluster: "dev".parse()?, host };
//! let credential = Credential::new(&root, names, Bootstrap { log, object: vec![] });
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
mod read_key;
mod sealed;
mod seed;

pub use credential::{Bootstrap, Credential, Names};
pub use encoding::Format;
pub use error::{Error, Result};
pub use id::Id;
pub use iroh_base::{EndpointId, SecretKey};
pub use level::{Cluster, Host, Level, Parent, Root, Service};
pub use name::Name;
pub use read_key::ReadKey;
pub use sealed::Sealed;
pub use seed::Seed;
pub use ssh_key::SshSig;
