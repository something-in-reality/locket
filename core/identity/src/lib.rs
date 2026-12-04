//! The locket's root of trust: the seed hierarchy, sealing, admission signatures, the boot
//! [`Credential`], the persisted [`Format`], the TLS providers of every connection
//! ([`tls`](mod@tls)), atomic file writes ([`file`](mod@file)), an error's chain on one line
//! ([`Report`]), and the waits between retries ([`Backoff`]).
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
//! # Derivation
//!
//! Each derivation is BLAKE3, by name, under a fixed context string. The contexts that have
//! derived values keep the word `belmont`, since changing one changes every id and unseals
//! nothing; a new one says `locket`. A seed's id is the public half of its endpoint key, so a
//! renamed host or locket is another one, created anew. A host admits the hosts the newest
//! `Declaration` names and any `locket` process the locket's key signed.
//!
//! # The credential
//!
//! | Host | Holds | Kept current by |
//! |---|---|---|
//! | NixOS | `/boot/locket`: its seed, the locket's name and id, the log's id, the relay | `deploy`, over `locket ssh root@<host>`: one that differs is rewritten and the process restarted (`diff` shows `~ <host>` with `credential`); an unreachable host is listed and checked by the next `deploy` |
//! | Mac | Nothing: it derives its own from the key | |
//!
//! A NixOS host also holds its credential to the relay the newest `Declaration` states (version
//! 2): on a difference it writes `/boot/locket` again on that relay and ends, and systemd starts
//! it on it (`daemon`'s `relay`).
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

mod backoff;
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
pub mod tls;

pub use backoff::Backoff;
pub use credential::{Credential, Names};
pub use encoding::Format;
pub use error::{Error, Result, Words};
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
