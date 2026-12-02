//! The cluster's root of trust: the seed hierarchy, the cluster key's admission signature,
//! sealing, the boot credential, the workspace's one persisted encoding, and the one way a file
//! is written whole ([`file`]).
//!
//! One root [`Seed`] derives every persistent key, level by level ([`Root`], [`Cluster`],
//! [`Host`]), each child by [`Name`]; a cluster's seed also derives the [`Log`]'s, which it seals
//! to the host that serves the log ([`Seed::seal_log`]). Every seed has one ed25519 endpoint key, whose public half is
//! its [`Id`], and one AES-256-SIV sealing key; a host's seed also derives its SSH host key and
//! the SSH user key its sshd authorizes. Sealing is symmetric: a seed opens what was sealed
//! to it, so whoever derives a seed opens what it opens, and authority flows down the hierarchy.
//! The cluster seed signs the endpoint id of each `belmont` process ([`Seed::sign`]), and the
//! cluster's id verifies the signature ([`Id::verify`]). A [`Credential`] carries a host's seed
//! and the ids it boots with. Every persisted value is a [`Format`]: postcard after a version.
//!
//! # Examples
//!
//! A cluster seals a secret for one of its hosts, and the host opens it with the seed its
//! credential carries:
//!
//! ```
//! use identity::{Credential, Names, Root, Seed};
//!
//! let root = Seed::<Root>::generate();
//! let cluster = root.child(&"dev".parse()?);
//! let host = "dev-3".parse()?;
//! let sealed = cluster.child(&host).seal(&[b"token"], b"hunter2");
//!
//! let names = Names { cluster: "dev".parse()?, host };
//! let credential = Credential::new(&root, names, None);
//! assert_eq!(*credential.seed().open(&[b"token"], &sealed)?, b"hunter2");
//! # Ok::<(), identity::Error>(())
//! ```

mod credential;
mod encoding;
mod error;
pub mod file;
#[cfg(test)]
mod fixture;
mod id;
mod level;
mod name;
mod sealed;
mod seed;

pub use credential::{Credential, Names};
pub use encoding::Format;
pub use error::{Error, Result};
pub use id::Id;
pub use iroh_base::{EndpointId, RelayUrl, SecretKey, Signature};
pub use level::{Cluster, Host, Level, Log, Parent, Root};
pub use name::{Name, UserName};
pub use sealed::Sealed;
pub use seed::Seed;

/// The release version of this belmont, a semantic version: the flake's `BELMONT_VERSION` at build
/// time, `0.0.0` in a build outside it.
pub const VERSION: &str = match option_env!("BELMONT_VERSION") {
    Some(version) => version,
    None => "0.0.0",
};
