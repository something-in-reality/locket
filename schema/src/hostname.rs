//! [`Hostname`]: a name in DNS that a locket serves or gives records.

use std::borrow::{Borrow, Cow};
use std::fmt;
use std::ops::Deref;
use std::str::FromStr;

use postcard_schema::Schema;
use postcard_schema::schema::NamedType;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::ParseError;

/// The longest hostname, in bytes: RFC 1035's 255 octets of a name on the wire, less its length
/// octets.
const MAX_LEN: usize = 253;

/// The longest label: RFC 1035's limit.
const MAX_LABEL: usize = 63;

/// A domain name, written without its trailing dot: labels of lowercase letters, digits, `-` and
/// `_`, each of 1 to 63 bytes, not beginning or ending with `-`, joined by `.`, at most 253 bytes.
///
/// `_` admits the service labels records are named by (RFC 8552), as `_dmarc.example.org`. A
/// hostname is lowercase: names compare without case. It is written and read as its text, and
/// its postcard is a string's. Deserializing parses.
///
/// # Examples
///
/// ```
/// use schema::Hostname;
///
/// const SITE: Hostname = Hostname::from_static("example.org");
/// assert_eq!("example.org".parse::<Hostname>()?, SITE);
/// assert!("_dmarc.example.org".parse::<Hostname>().is_ok());
/// for refused in ["", "Example.org", "example.org.", "-a.org", "a..org", "a b.org"] {
///     assert!(refused.parse::<Hostname>().is_err(), "{refused}");
/// }
/// # Ok::<(), schema::Error>(())
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct Hostname(Cow<'static, str>);

impl Hostname {
    /// Returns the hostname `name`.
    ///
    /// # Panics
    ///
    /// Panics where `name` is not a hostname: at compile time in a constant.
    #[must_use]
    pub const fn from_static(name: &'static str) -> Hostname {
        assert!(is_hostname(name.as_bytes()), "a hostname is a domain name");
        Hostname(Cow::Borrowed(name))
    }

    /// Returns the hostname's text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Returns whether `bytes` are a hostname.
const fn is_hostname(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > MAX_LEN {
        return false;
    }
    let (mut start, mut at) = (0, 0);
    while at <= bytes.len() {
        if at == bytes.len() || bytes[at] == b'.' {
            if !is_label(bytes, start, at) {
                return false;
            }
            start = at + 1;
        } else if !(bytes[at].is_ascii_lowercase()
            || bytes[at].is_ascii_digit()
            || bytes[at] == b'-'
            || bytes[at] == b'_')
        {
            return false;
        }
        at += 1;
    }
    true
}

/// Returns whether `bytes[start..end]` is a label: 1 to 63 bytes, not beginning or ending with
/// `-`.
const fn is_label(bytes: &[u8], start: usize, end: usize) -> bool {
    end > start && end - start <= MAX_LABEL && bytes[start] != b'-' && bytes[end - 1] != b'-'
}

impl FromStr for Hostname {
    type Err = ParseError;

    /// Parses a hostname.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] where the text is not a hostname.
    fn from_str(text: &str) -> Result<Hostname, ParseError> {
        Hostname::try_from(text.to_owned())
    }
}

impl TryFrom<String> for Hostname {
    type Error = ParseError;

    /// Parses a hostname, keeping the text it parsed.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] where the text is not a hostname.
    fn try_from(text: String) -> Result<Hostname, ParseError> {
        if is_hostname(text.as_bytes()) {
            Ok(Hostname(Cow::Owned(text)))
        } else {
            Err(ParseError::new("hostname", text))
        }
    }
}

impl From<Hostname> for String {
    fn from(hostname: Hostname) -> String {
        hostname.0.into_owned()
    }
}

impl Deref for Hostname {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for Hostname {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Indexes a `BTreeMap<Hostname, _>` by `&str`. `Eq`, `Ord` and `Hash` agree with `str`'s, as
/// `Borrow` requires.
impl Borrow<str> for Hostname {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl PartialEq<str> for Hostname {
    fn eq(&self, other: &str) -> bool {
        *self.0 == *other
    }
}

impl PartialEq<&str> for Hostname {
    fn eq(&self, other: &&str) -> bool {
        *self.0 == **other
    }
}

impl fmt::Display for Hostname {
    /// Writes the hostname; `pad` applies the formatter's width and alignment.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

impl Schema for Hostname {
    /// A string's: a hostname is written as its text.
    const SCHEMA: &'static NamedType = String::SCHEMA;
}
