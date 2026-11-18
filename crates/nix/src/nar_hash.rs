//! [`NarHash`]: the SHA-256 hash of a store object's NAR serialisation.

use std::fmt;
use std::str::FromStr;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::error::{Error, Result};

/// The SRI prefix of a SHA-256 hash.
const SHA256: &str = "sha256-";

/// The SHA-256 hash of a NAR serialisation, nix's `narHash`: what pins a tree a fetch returns.
///
/// Its text is SRI, `sha256-` and standard base64, as nix prints it, and serde writes the text.
///
/// # Examples
///
/// ```
/// use nix::NarHash;
///
/// let hash: NarHash = "sha256-xGE8dfzjbWHHBekBW4Vol8kArlK65oTCSG/bVNcyYDc=".parse()?;
/// assert_eq!(hash.to_string(), "sha256-xGE8dfzjbWHHBekBW4Vol8kArlK65oTCSG/bVNcyYDc=");
/// # Ok::<(), nix::Error>(())
/// ```
///
/// Public as the type of [`PathInfo::nar_hash`](crate::PathInfo::nar_hash) and
/// [`Tree::nar_hash`](crate::Tree::nar_hash), which callers hold by inference.
#[derive(
    Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct NarHash([u8; 32]);

impl NarHash {
    /// Returns the hash's bytes.
    pub(crate) fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl From<[u8; 32]> for NarHash {
    fn from(bytes: [u8; 32]) -> Self {
        NarHash(bytes)
    }
}

impl FromStr for NarHash {
    type Err = Error;

    /// Parses SRI: `sha256-` and the standard base64 of 32 bytes.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] when the text is anything else.
    fn from_str(text: &str) -> Result<Self> {
        text.strip_prefix(SHA256)
            .and_then(|digest| STANDARD.decode(digest).ok())
            .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
            .map(NarHash)
            .ok_or_else(|| Error::value("a SHA-256 hash in SRI, `sha256-<base64>`", text))
    }
}

impl fmt::Display for NarHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{SHA256}{}", STANDARD.encode(self.0))
    }
}

impl fmt::Debug for NarHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NarHash({self})")
    }
}
