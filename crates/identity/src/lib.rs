//! The locket's root of trust: the seed hierarchy, sealing, admission signatures, the boot
//! [`Credential`], the persisted [`Format`], atomic file writes ([`file`](mod@file)), and an
//! error's chain on one line ([`Report`]).
//!
//! One root [`Seed`] derives every persistent key, level by level ([`Root`], [`Locket`],
//! [`Host`]), each child by [`Name`]; a locket's seed also derives the [`Log`]'s. Every seed has
//! an ed25519 endpoint key, whose public half is its [`Id`], and an AES-256-SIV sealing key; a
//! host's seed also derives its SSH host and user keys. Whoever derives a seed opens what is sealed
//! to it, so authority flows down the hierarchy. The locket seed signs each `locket` process's
//! endpoint id for admission ([`Seed::sign`], [`Id::verify`]).
//!
//! No key is generated on a host and none is copied between hosts. A NixOS host holds one file,
//! its [`Credential`]: its seed, the locket's name and id, the log's id and the relay. A Mac holds
//! the root and derives its own.
//!
//! # Examples
//!
//! A locket seals a secret for one of its hosts, and the host opens it with the seed its
//! credential carries:
//!
//! ```
//! use identity::{Credential, Names, Root, Seed};
//!
//! let root = Seed::<Root>::generate();
//! let locket = root.child(&"dev".parse()?);
//! let host = "dev-3".parse()?;
//! let sealed = locket.child(&host).seal(&[b"token"], b"hunter2");
//!
//! let names = Names { locket: "dev".parse()?, host };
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
pub use level::{Host, Level, Locket, Log, Parent, Root};
pub use name::{Name, UserName};
pub use report::Report;
pub use sealed::Sealed;
pub use seed::Seed;

/// The release version: the flake's `LOCKET_VERSION` at build time, or `0.0.0` outside it.
pub const VERSION: &str = match option_env!("LOCKET_VERSION") {
    Some(version) => version,
    None => "0.0.0",
};
