//! The locket's root of trust: every key is derived from one root [`Seed`], level by level, each
//! child by its [`Name`].
//!
//! ```text
//! Seed<Root>                the key
//! └─ Seed<Locket>           by the locket's name
//!    └─ Seed<Host>          by the host's name
//!       └─ Seed<Component>  by the component's name
//! ```
//!
//! A derivation is BLAKE3 `derive_key` under a context of its own, so renaming a host, a component
//! or a locket makes a new one. Whoever can derive a seed can open what is sealed to it. No key is
//! generated on a host: a host stores one [`Credential`], derives the seeds of its components from
//! it, and answers a component through `locket:key`. Only the files' key ([`FilesKey`]) is on more
//! than one host.

mod credential;
mod encoding;
mod error;
mod files;
mod id;
#[cfg(test)]
mod known;
mod level;
mod name;
mod path;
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
pub use path::Path;
pub use sealed::Sealed;
pub use seed::{Kind, Seed};
pub use token::{Claims, issuer, jwk, token};

/// The release of locket.
pub const VERSION: &str = include_str!("../../../version").trim_ascii();
