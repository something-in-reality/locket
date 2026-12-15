//! [`Name`], the DNS label that names a locket, a host or a component.

use std::borrow::{Borrow, Cow};
use std::fmt;
use std::ops::Deref;
use std::str::FromStr;

use postcard_schema::Schema;
use postcard_schema::schema::NamedType;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::error::{Error, Result};

/// The maximum length of a label, as specified by RFC 1035.
const MAX_LEN: usize = 63;

/// The description of a valid [`Name`] in a parse error.
const EXPECTED: &str = "a DNS label of lowercase letters, digits and `-`, beginning and ending \
                        with a letter or digit, at most 63 characters";

/// A DNS label: lowercase letters, digits and dashes, beginning and ending on a letter or a digit,
/// at most 63 characters. It names a locket, a host or a component.
///
/// The grammar is the host name label of RFC 1123 section 2.1, so `012` is a name, restricted to
/// lowercase: host names compare case-insensitively, and the bytes of a name are key material.
/// systemd's `hostname_is_valid` and NixOS's `networking.hostName` accept every `Name`.
///
/// A name is written and read as text, and encoded in postcard as a string. Deserializing parses.
///
/// # Examples
///
/// ```
/// use identity::Name;
///
/// let name: Name = "dev-3".parse()?;
/// assert_eq!(name.to_string(), "dev-3");
/// assert!("012".parse::<Name>().is_ok());
/// assert!("Dev_3".parse::<Name>().is_err());
/// # Ok::<(), identity::Error>(())
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct Name(Cow<'static, str>);

impl Name {
    /// Returns the name `label`.
    ///
    /// # Panics
    ///
    /// Panics if `label` is not a DNS label. In a constant, this is a compile-time error.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::Name;
    ///
    /// const LOG: Name = Name::from_static("log");
    /// assert_eq!(LOG, "log");
    /// ```
    ///
    /// A constant that is not a DNS label fails to compile:
    ///
    /// ```compile_fail,E0080
    /// const NAME: identity::Name = identity::Name::from_static("Dev_3");
    /// ```
    #[must_use]
    pub const fn from_static(label: &'static str) -> Name {
        assert!(is_label(label.as_bytes()), "a name is a DNS label");
        Name(Cow::Borrowed(label))
    }

    /// Returns the label.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Returns whether `bytes` are a DNS label of at most [`MAX_LEN`] bytes.
const fn is_label(bytes: &[u8]) -> bool {
    let (Some(&first), Some(&last)) = (bytes.first(), bytes.last()) else {
        return false;
    };
    if bytes.len() > MAX_LEN || !alphanumeric(first) || !alphanumeric(last) {
        return false;
    }
    let mut at = 0;
    while at < bytes.len() {
        if !alphanumeric(bytes[at]) && bytes[at] != b'-' {
            return false;
        }
        at += 1;
    }
    true
}

/// Returns whether `byte` is a lowercase letter or a digit.
const fn alphanumeric(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit()
}

impl FromStr for Name {
    type Err = Error;

    /// Parses a DNS label.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Value`] if the text is not a name.
    fn from_str(text: &str) -> Result<Name> {
        Name::try_from(text.to_owned())
    }
}

impl TryFrom<String> for Name {
    type Error = Error;

    /// Parses a DNS label, reusing the parsed `String`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Value`] if the text is not a name.
    fn try_from(text: String) -> Result<Name> {
        if is_label(text.as_bytes()) {
            Ok(Name(Cow::Owned(text)))
        } else {
            Err(Error::Value {
                expected: EXPECTED,
                found: text,
                source: None,
            })
        }
    }
}

impl From<Name> for String {
    fn from(name: Name) -> String {
        name.0.into_owned()
    }
}

impl Deref for Name {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for Name {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Name {
    /// Writes the label; `pad` applies the formatter's width and alignment.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

/// Allows indexing a `BTreeMap<Name, _>` or `HashSet<Name>` by `&str`. `Eq`, `Ord` and `Hash`
/// agree with those of `str`, as `Borrow` requires.
impl Borrow<str> for Name {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl PartialEq<str> for Name {
    fn eq(&self, other: &str) -> bool {
        *self.0 == *other
    }
}

impl PartialEq<&str> for Name {
    fn eq(&self, other: &&str) -> bool {
        *self.0 == **other
    }
}

impl Schema for Name {
    /// The schema of a string, because a name is written as its text.
    const SCHEMA: &'static NamedType = String::SCHEMA;
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use proptest::prelude::*;
    use proptest::sample::Index;

    use super::*;

    /// Returns the postcard encoding of `value`.
    fn encode<T: serde::Serialize + ?Sized>(value: &T) -> Vec<u8> {
        postcard::to_allocvec(value).expect("postcard encodes to a vector")
    }

    /// The DNS label grammar as a proptest regex.
    const LABEL: &str = "[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?";

    // Labels that violate the grammar in one way: empty, a leading dash, a trailing dash, a
    // character outside the alphabet, or a length over `MAX_LEN`.
    fn invalid() -> impl Strategy<Value = String> {
        let outside = any::<char>().prop_filter("a character outside the alphabet", |c| {
            !(c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-')
        });
        prop_oneof![
            Just(String::new()),
            LABEL.prop_map(|label| format!("-{label}")),
            LABEL.prop_map(|label| format!("{label}-")),
            (LABEL, any::<Index>(), outside).prop_map(|(mut label, at, c)| {
                label.insert(at.index(label.len() + 1), c);
                label
            }),
            (MAX_LEN + 1..=2 * MAX_LEN).prop_map(|len| "a".repeat(len)),
        ]
    }

    #[test]
    fn a_name_is_a_dns_label() {
        let (longest, long) = ("a".repeat(MAX_LEN), "a".repeat(MAX_LEN + 1));
        for label in ["dev-3", "012", "a", "x-1-y", longest.as_str()] {
            assert_eq!(label.parse::<Name>().expect("a DNS label").as_str(), label);
        }
        for refused in [
            "",
            "-dev",
            "dev-",
            "Dev",
            "dev_3",
            "dev.3",
            "dév",
            long.as_str(),
        ] {
            assert_matches!(refused.parse::<Name>(), Err(Error::Value { .. }));
        }
    }

    proptest! {
        #[test]
        fn a_label_parses_and_displays_as_written(text in LABEL) {
            let name: Name = text.parse().expect("a DNS label");
            prop_assert_eq!(name.as_str(), text.as_str());
            prop_assert_eq!(name.to_string(), text);
        }

        #[test]
        fn an_invalid_label_is_refused(text in invalid()) {
            let parsed = text.parse::<Name>();
            prop_assert!(matches!(parsed, Err(Error::Value { .. })), "{text:?} parsed as {parsed:?}");
        }

        // A name has the same postcard encoding as its text, and decoding parses the text.
        #[test]
        fn a_name_decodes_as_it_encodes(text in LABEL, refused in invalid()) {
            let name: Name = text.parse().expect("a DNS label");
            prop_assert_eq!(encode(&name), encode(&text));
            prop_assert_eq!(postcard::from_bytes::<Name>(&encode(&name)).ok(), Some(name));
            prop_assert!(postcard::from_bytes::<Name>(&encode(&refused)).is_err());
        }
    }
}
