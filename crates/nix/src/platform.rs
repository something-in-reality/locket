//! [`Platform`]: the platform a host's system runs on, as nixpkgs' `hostPlatform` names it.

use serde_with::{DeserializeFromStr, SerializeDisplay};
use strum::{Display, EnumString};

use crate::error::Error;

/// A platform belmont builds for: an architecture on Linux, as nix spells the pair and nixpkgs'
/// `hostPlatform` takes it. `Display`, `FromStr` and serde use that spelling.
///
/// # Examples
///
/// ```
/// use nix::Platform;
///
/// let platform: Platform = "aarch64-linux".parse()?;
/// assert_eq!(platform, Platform::Aarch64Linux);
/// assert_eq!(platform.to_string(), "aarch64-linux");
/// assert!("aarch64-darwin".parse::<Platform>().is_err());
/// # Ok::<(), nix::Error>(())
/// ```
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Display,
    EnumString,
    SerializeDisplay,
    DeserializeFromStr,
)]
#[strum(parse_err_ty = Error, parse_err_fn = refused)]
pub enum Platform {
    /// 64-bit x86 Linux, `x86_64-linux`.
    #[strum(serialize = "x86_64-linux")]
    X86_64Linux,
    /// 64-bit ARM Linux, `aarch64-linux`.
    #[strum(serialize = "aarch64-linux")]
    Aarch64Linux,
}

/// Returns the refusal of `text`, which names a platform outside the two belmont builds for.
fn refused(text: &str) -> Error {
    Error::value("`x86_64-linux` or `aarch64-linux`", text)
}
