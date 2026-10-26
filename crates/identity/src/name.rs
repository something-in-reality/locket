//! [`Name`]: the DNS label a seed derives its children under. A host's name is its
//! `networking.hostName`, and cluster and host names appear in cloud resource names, which take
//! the same grammar.

use std::borrow::Borrow;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// The longest label: RFC 1035's limit, which cloud resource names share.
pub(crate) const MAX_LEN: usize = 63;

/// A DNS label: a lowercase letter, then lowercase letters, digits and dashes, ending on a letter
/// or a digit, at most 63 characters.
///
/// A `Name` holds the text it parsed from, byte for byte, and the derivation uses those bytes as
/// key material. Deserializing parses, so a serialized value that breaks the grammar fails to decode.
///
/// # Examples
///
/// ```
/// use identity::Name;
///
/// let name: Name = "dev-3".parse()?;
/// assert_eq!(name.to_string(), "dev-3");
/// assert!("Dev_3".parse::<Name>().is_err());
/// # Ok::<(), identity::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Name(String);

impl Name {
    /// Returns the label.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::Name;
    ///
    /// let name: Name = "dev-3".parse()?;
    /// assert_eq!(name.as_str(), "dev-3");
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for Name {
    type Err = Error;

    /// Parses a DNS label.
    ///
    /// # Errors
    ///
    /// [`Error::Name`] when the text breaks the grammar.
    fn from_str(text: &str) -> Result<Self> {
        Name::try_from(text.to_owned())
    }
}

impl TryFrom<String> for Name {
    type Error = Error;

    /// Parses a DNS label, keeping the text it parsed.
    ///
    /// # Errors
    ///
    /// [`Error::Name`] when the text breaks the grammar.
    fn try_from(text: String) -> Result<Self> {
        let label = text.len() <= MAX_LEN
            && text.starts_with(|c: char| c.is_ascii_lowercase())
            && text.ends_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
            && text
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if label {
            Ok(Name(text))
        } else {
            Err(Error::Name { found: text })
        }
    }
}

impl From<Name> for String {
    fn from(name: Name) -> String {
        name.0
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

/// Indexes a `BTreeMap<Name, _>` or `HashSet<Name>` by `&str`. `Eq`, `Ord` and `Hash` agree with
/// `str`'s, as `Borrow` requires.
impl Borrow<str> for Name {
    fn borrow(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use proptest::sample::Index;

    use super::*;
    use crate::fixture::LABEL;

    // Labels that break the grammar in one place: empty, a leading digit or dash, a trailing
    // dash, a character outside the alphabet, or a length past `MAX_LEN`.
    fn invalid() -> impl Strategy<Value = String> {
        let outside = any::<char>().prop_filter("a character outside the alphabet", |c| {
            !(c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-')
        });
        prop_oneof![
            Just(String::new()),
            (0..10u8, LABEL).prop_map(|(digit, label)| format!("{digit}{label}")),
            LABEL.prop_map(|label| format!("-{label}")),
            LABEL.prop_map(|label| format!("{label}-")),
            (LABEL, any::<Index>(), outside).prop_map(|(mut label, at, c)| {
                label.insert(at.index(label.len() + 1), c);
                label
            }),
            (MAX_LEN + 1..=2 * MAX_LEN).prop_map(|len| "a".repeat(len)),
        ]
    }

    proptest! {
        #[test]
        fn label_parses_and_displays_as_written(text in LABEL) {
            let name: Name = text.parse().expect("a DNS label");
            prop_assert_eq!(name.as_str(), text.as_str());
            prop_assert_eq!(name.to_string(), text);
        }

        #[test]
        fn invalid_label_is_refused(text in invalid()) {
            let parsed = text.parse::<Name>();
            prop_assert!(matches!(parsed, Err(Error::Name { .. })), "{text:?} parsed as {parsed:?}");
        }

        #[test]
        fn name_decodes_as_it_encodes(text in LABEL) {
            let name: Name = text.parse().expect("a DNS label");
            let bytes = postcard::to_allocvec(&name).expect("a name encodes");
            let decoded: Name = postcard::from_bytes(&bytes).expect("a name");
            prop_assert_eq!(decoded, name);
        }

        // Deserializing parses: the encoding of an invalid label fails to decode as a name.
        #[test]
        fn invalid_label_fails_to_decode(text in invalid()) {
            let bytes = postcard::to_allocvec(&text).expect("a string encodes");
            prop_assert!(postcard::from_bytes::<Name>(&bytes).is_err());
        }
    }
}
