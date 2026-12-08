//! The locket's root of trust: the seed hierarchy, sealing, admission signatures, PASETO tokens
//! ([`paseto`]), the boot [`Credential`], the persisted [`Format`], atomic file writes
//! ([`file`](mod@file), on Unix), and an error's chain on one line ([`Report`]).
//!
//! One root [`Seed`] derives every persistent key, level by level, each child by [`Name`]:
//!
//! ```text
//! Seed<Root>                the key
//! └─ Seed<Locket>           by the locket's name
//!    └─ Seed<Host>          by the host's name
//!       └─ Seed<Component>  by the component's name
//! ```
//!
//! Every seed has an ed25519 endpoint key, whose public half is its [`Id`], and an AES-256-SIV
//! sealing key; a host's seed also derives its SSH host and user keys and the values it derives
//! by name. Whoever derives a seed opens what is sealed to it, so authority flows down the
//! hierarchy. The locket seed signs each `locket` process's endpoint id for admission
//! ([`Seed::sign`], [`Id::verify`]).
//!
//! No key is generated on a host and none is copied between hosts. A principal on a host holds
//! one [`Credential`]: its seed, the locket's name and id, the store hosts' ids when it was
//! placed, and the relay. A NixOS host holds a `Credential<Host>`, and derives each of its
//! components' seeds from it ([`Seed::component`]); a Mac holds the root and derives its own.
//!
//! # Derivation
//!
//! Each derivation is BLAKE3 `derive_key`, by name, under a fixed context string that says
//! `locket`, a date and its purpose. A seed's id is the public half of its endpoint key, so a
//! renamed host, component or locket is another one, created anew.
//!
//! # The credential
//!
//! | Principal | Holds | Kept current by |
//! |---|---|---|
//! | NixOS host | `/boot/locket`, a `Credential<Host>` | `deploy` |
//! | Component | Nothing: its host's kernel derives its seed and hands it the seed as a setting | |
//! | Mac | Nothing: it derives its own from the key | |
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
//! let credential = Credential::new(&root, names, &[], None);
//! assert_eq!(*credential.seed().open(&[b"token"], &sealed)?, b"hunter2");
//! # Ok::<(), identity::Error>(())
//! ```

mod credential;
mod encoding;
mod error;
#[cfg(unix)]
pub mod file;
#[cfg(test)]
mod fixture;
mod id;
mod level;
mod name;
pub mod paseto;
mod report;
mod sealed;
mod seed;
pub mod token;

pub use credential::{Credential, Names};
pub use encoding::Format;
pub use error::{Error, Result, Words};
pub use id::Id;
pub use iroh_base::{EndpointId, RelayUrl, SecretKey, Signature};
pub use level::{Component, Host, Level, Locket, Parent, Root};
pub use name::{Name, UserName};
pub use report::Report;
pub use sealed::Sealed;
pub use seed::Seed;

/// The release version: the flake's `LOCKET_VERSION` at build time, or the workspace's outside it.
pub const VERSION: &str = match option_env!("LOCKET_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};
