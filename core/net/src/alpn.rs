//! [`Alpn`], the name of a protocol an endpoint serves.

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::error::{Error, Result};

/// The name of a protocol an endpoint serves, as TLS's ALPN extension carries it (RFC 7301): 1
/// to 255 bytes of printable ASCII without spaces, as `locket/log/1`.
///
/// # Examples
///
/// ```
/// use net::Alpn;
///
/// const LOG: Alpn = Alpn::from_static("locket/log/1");
/// assert_eq!(LOG.as_bytes(), b"locket/log/1");
/// assert_eq!("locket/log/1".parse::<Alpn>()?, LOG);
/// assert!("".parse::<Alpn>().is_err());
/// assert!("locket log".parse::<Alpn>().is_err());
/// # Ok::<(), net::Error>(())
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct Alpn(Cow<'static, str>);

impl Alpn {
    /// Returns the protocol named `text`.
    ///
    /// # Panics
    ///
    /// Panics if `text` is no protocol's name, at compile time for a constant.
    #[must_use]
    pub const fn from_static(text: &'static str) -> Alpn {
        assert!(is_alpn(text.as_bytes()), "expected an ALPN");
        Alpn(Cow::Borrowed(text))
    }

    /// Returns the name's bytes, as TLS carries them.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }

    /// Returns the name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Returns whether `bytes` are 1 to 255 bytes of printable ASCII without spaces.
const fn is_alpn(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > 255 {
        return false;
    }
    let mut index = 0;
    while index < bytes.len() {
        if !bytes[index].is_ascii_graphic() {
            return false;
        }
        index += 1;
    }
    true
}

impl FromStr for Alpn {
    type Err = Error;

    /// Parses a protocol's name.
    ///
    /// # Errors
    ///
    /// [`Error::Alpn`] if the text is not 1 to 255 bytes of printable ASCII without spaces.
    fn from_str(text: &str) -> Result<Self> {
        Alpn::try_from(text.as_bytes())
    }
}

impl TryFrom<&[u8]> for Alpn {
    type Error = Error;

    /// Reads a protocol's name as TLS carries it.
    ///
    /// # Errors
    ///
    /// [`Error::Alpn`] if the bytes are not 1 to 255 bytes of printable ASCII without spaces.
    fn try_from(bytes: &[u8]) -> Result<Self> {
        match std::str::from_utf8(bytes) {
            Ok(text) if is_alpn(bytes) => Ok(Alpn(Cow::Owned(text.to_owned()))),
            _ => Err(Error::Alpn {
                found: String::from_utf8_lossy(bytes).into_owned(),
            }),
        }
    }
}

impl AsRef<[u8]> for Alpn {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

impl fmt::Display for Alpn {
    /// Writes the name.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
