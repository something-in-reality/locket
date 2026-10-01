//! The nix boundary: what `nix`, `nix-store` and `nix-env` answer for, in
//! nix's own vocabulary. Eight verbs run the three programs, each spelling the
//! flags it runs under, taking parsed types and returning parsed types, so no
//! caller writes a nix flag and no caller reads a nix string. Proc is the
//! boundary, so an embedded nix later replaces the verbs and nothing above
//! them.
//!
//! The crate owns no expression, no cache and no NixOS: `build` composes the
//! expressions, `object` serves the cache, and `belmont-nixos` activates a
//! generation. This owns the formats and the runs between them. The store path
//! grammar is `protocol`'s, because the log carries store paths.

mod error;
mod flake;
mod hash;
mod info;
mod run;
mod signature;
#[cfg(feature = "fixture")]
mod system;

pub use error::{Error, Result};
pub use flake::FlakeRef;
pub use hash::{CaHash, NixHash};
#[cfg(feature = "fixture")]
pub use info::NarInfo;
pub use info::PathInfo;
pub use run::{
    Locked, Options, Prefetched, build, dump, dump_db, load_db, path_info, prefetch, realise,
    set_profile,
};
pub use signature::Signature;
#[cfg(feature = "fixture")]
pub use system::System;

use std::fmt::Display;
use std::str::FromStr;

use serde::{Deserialize, Deserializer};

/// Reads one of nix's spellings through its [`FromStr`].
///
/// nix answers JSON whose keys and values are its own text; every type here
/// parses that text one way, and this is the body each [`Deserialize`] impl
/// is.
fn from_text<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: FromStr,
    T::Err: Display,
{
    let text = String::deserialize(deserializer)?;
    text.parse().map_err(serde::de::Error::custom)
}
