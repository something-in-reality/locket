//! The locket's root of trust: the [`Name`]s keys derive by, the seed hierarchy, sealing,
//! signatures, OIDC tokens, the [`Credential`] a principal starts from, and the persisted
//! [`Format`].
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
//! Every seed has an ed25519 endpoint key, whose public half is its [`Id`], a P-256 key, which
//! the outside verifies ([`Seed::p256_key`], [`token()`]), and an AES-256-SIV sealing key.
//! Whoever derives a seed opens what is sealed to it, so authority flows down the hierarchy. The
//! locket seed's endpoint key signs bytes ([`Seed::sign`]), and the locket's id verifies them
//! ([`Id::verify`]).
//!
//! No key is generated on a host and none is copied between hosts. A host holds one
//! [`Credential`]: its seed, the names of its locket and host, the locket's id, and the relay. It
//! derives each of its components' seeds from it ([`Seed::component`]).
//!
//! # Derivation
//!
//! Each derivation is BLAKE3 `derive_key`, by name, under a fixed context string that says
//! `locket`, a date and its purpose. A seed's id is the public half of its endpoint key, so a
//! renamed host, component or locket is another one, created anew.
//!
//! # The credential
//!
//! | Principal | Holds |
//! |---|---|
//! | NixOS host | A `Credential<Host>`, systemd's credential `locket`: from a hypervisor's SMBIOS string, a provider's volume, or [`Credential::PATH`] on a host a person brings |
//! | Mac | A `Credential<Host>` at [`Credential::DARWIN_PATH`] |
//! | Component | Nothing: its host's kernel derives its seed, signs with it, and hands it over as the setting `key` where the component's grants name it |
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
#[cfg(test)]
mod fixture;
mod id;
mod level;
mod name;
mod sealed;
mod seed;
mod token;

pub use credential::{Credential, Names};
pub use encoding::Format;
pub use error::{Error, Mnemonic, Result};
pub use id::Id;
pub use iroh_base::{EndpointId, RelayUrl, SecretKey, Signature};
pub use level::{Component, Host, Level, Locket, Parent, Root};
pub use name::Name;
pub use sealed::Sealed;
pub use seed::Seed;
pub use token::{Claims, issuer, jwk, sign, token};

/// The release version: the flake's `LOCKET_VERSION` at build time, or the workspace's outside it.
pub const VERSION: &str = match option_env!("LOCKET_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};
