//! The cluster's root of trust: the seed hierarchy, sealing, admission signatures, the boot
//! [`Credential`], the persisted [`Format`], atomic file writes ([`file`](mod@file)), and an
//! error's chain on one line ([`Report`]).
//!
//! One root [`Seed`] derives every persistent key, level by level ([`Root`], [`Cluster`],
//! [`Host`]), each child by [`Name`]; a cluster's seed also derives the [`Log`]'s. Every seed has
//! an ed25519 endpoint key, whose public half is its [`Id`], and an AES-256-SIV sealing key; a
//! host's seed also derives its SSH host and user keys. Whoever derives a seed opens what is sealed
//! to it, so authority flows down the hierarchy. The cluster seed signs each `belmont` process's
//! endpoint id for admission ([`Seed::sign`], [`Id::verify`]).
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
mod report;
mod sealed;
mod seed;

pub use credential::{Credential, Names};
pub use encoding::Format;
pub use error::{Error, Result};
pub use id::Id;
pub use iroh_base::{EndpointId, RelayUrl, SecretKey, Signature};
pub use level::{Cluster, Host, Level, Log, Parent, Root};
pub use name::{Name, UserName};
pub use report::Report;
pub use sealed::Sealed;
pub use seed::Seed;

/// The release version: the flake's `BELMONT_VERSION` at build time, or `0.0.0` outside it.
pub const VERSION: &str = match option_env!("BELMONT_VERSION") {
    Some(version) => version,
    None => "0.0.0",
};
