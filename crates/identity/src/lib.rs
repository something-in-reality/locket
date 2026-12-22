//! The locket's root of trust: the [`Name`]s used in key derivation, the seed hierarchy, sealing,
//! signatures, OIDC tokens, the [`Credential`] that a principal starts from, and the persisted
//! [`Format`].
//!
//! Every persistent key is derived from one root [`Seed`], level by level, each child by its
//! [`Name`]:
//!
//! ```text
//! Seed<Root>                the key
//! └─ Seed<Locket>           by the locket's name
//!    └─ Seed<Host>          by the host's name
//!       └─ Seed<Component>  by the component's name
//! ```
//!
//! Every seed has an ed25519 endpoint key, whose public half is its [`Id`], a P-256 key, which
//! external services verify ([`Seed::p256_key`], [`token()`]), and an AES-256-SIV sealing key.
//! Anyone who can derive a seed can open what is sealed to it, so authority flows down the
//! hierarchy. The endpoint key of the locket seed signs bytes ([`Seed::sign`]), and the locket's
//! id verifies them ([`Id::verify`]). The root seed's sealing key alone seals the files of a locket's
//! directory, and is shared with each host ([`FilesKey`]).
//!
//! No key is generated on a host, and only the files' key is on more than one. A host stores one
//! [`Credential`]: its seed, the names of its locket and host, the locket's id, and the relay. The
//! host derives the seed of each of its components from it ([`Seed::component`]).
//!
//! # Derivation
//!
//! Each derivation is BLAKE3 `derive_key` of a name, under a fixed context string that contains
//! `locket`, a date and the purpose. A seed's id is the public half of its endpoint key, so
//! renaming a host, component or locket creates a new one.
//!
//! # The credential
//!
//! | Principal | Stores |
//! |---|---|
//! | NixOS host | A `Credential<Host>`, as the systemd credential `locket`: the file [`Credential::PATH`] on its ESP, written by its provider or installed by the person who sets up the machine |
//! | Mac | A `Credential<Host>` at [`Credential::DARWIN_PATH`] |
//! | Component | Nothing: the host's kernel derives the component's seed and signs, derives and opens with it for the component, through `locket:key` |
//!
//! # Examples
//!
//! A locket seals a secret for one of its hosts, and the host opens it with the seed in its
//! credential:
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
mod files;
#[cfg(test)]
mod fixture;
mod id;
mod level;
mod name;
mod sealed;
mod seed;
mod text;
mod token;

pub use credential::{Credential, Names};
pub use encoding::Format;
pub use error::{Error, Mnemonic, Result};
pub use files::FilesKey;
pub use id::Id;
pub use iroh_base::{EndpointId, RelayUrl, SecretKey, Signature};
pub use level::{Component, Host, Level, Locket, Parent, Root};
pub use name::Name;
pub use sealed::Sealed;
pub use seed::{Kind, Seed, egress};
pub use token::{Claims, issuer, jwk, token};

/// The release version, which is the workspace version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
