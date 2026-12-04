//! [`Platform`], the platform a host's system runs on.

use serde_with::{DeserializeFromStr, SerializeDisplay};
use strum::{Display, EnumString};

use crate::error::Error;

/// A platform locket builds for, as nix's `system` and nixpkgs' `hostPlatform` spell it.
///
/// `Display`, `FromStr` and serde use that spelling.
///
/// # Examples
///
/// ```
/// use nix::Platform;
///
/// let platform: Platform = "aarch64-darwin".parse()?;
/// assert_eq!(platform, Platform::Aarch64Darwin);
/// assert_eq!(platform.to_string(), "aarch64-darwin");
/// assert!("riscv64-linux".parse::<Platform>().is_err());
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
    /// 64-bit x86 Darwin, `x86_64-darwin`.
    #[strum(serialize = "x86_64-darwin")]
    X86_64Darwin,
    /// 64-bit ARM Darwin, `aarch64-darwin`.
    #[strum(serialize = "aarch64-darwin")]
    Aarch64Darwin,
}

impl Platform {
    /// The platform this program runs on, whose builds its machine's nix runs natively.
    pub const CURRENT: Platform = if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            Platform::Aarch64Darwin
        } else {
            Platform::X86_64Darwin
        }
    } else if cfg!(target_arch = "aarch64") {
        Platform::Aarch64Linux
    } else {
        Platform::X86_64Linux
    };

    /// Returns the Linux platform of this architecture, that of a guest on this platform.
    #[must_use]
    pub fn linux(self) -> Platform {
        match self {
            Platform::X86_64Linux | Platform::X86_64Darwin => Platform::X86_64Linux,
            Platform::Aarch64Linux | Platform::Aarch64Darwin => Platform::Aarch64Linux,
        }
    }

    /// Returns whether the platform's kernel is Darwin.
    #[must_use]
    pub fn is_darwin(self) -> bool {
        matches!(self, Platform::X86_64Darwin | Platform::Aarch64Darwin)
    }
}

/// Returns the error for `text`, which is not a platform locket builds for.
fn refused(text: &str) -> Error {
    Error::value(
        "`x86_64-linux`, `aarch64-linux`, `x86_64-darwin` or `aarch64-darwin`",
        text,
    )
}
