//! [`Name`], the DNS label a seed derives a child under, and [`UserName`].
//!
//! A cluster's name is its file's; a host's name is its `networking.hostName`.

use std::borrow::Borrow;
use std::fmt;
use std::str::FromStr;

use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::error::{Error, Result};

/// The longest label: RFC 1035's limit.
pub(crate) const MAX_LEN: usize = 63;

/// The longest user name, the limit of Linux's shadow utilities.
pub(crate) const USER_NAME_MAX: usize = 32;

/// What a [`Name`] is, as its refusal states.
const NAME: &str = "a name, a DNS label of lowercase letters, digits and `-`, beginning and ending \
                    with a letter or digit, at most 63 characters";

/// What a [`UserName`] is, as its refusal states.
const USER_NAME: &str = "a user name, a lowercase letter or `_`, then lowercase letters, digits, \
                         `_` and `-`, at most 32 characters, other than `root`";

/// The superuser, the name [`UserName`] refuses.
const ROOT: &str = "root";

/// A DNS label: lowercase letters, digits and dashes, beginning and ending on a letter or a digit,
/// at most 63 characters.
///
/// The grammar is a host name label per RFC 1123 section 2.1, so `012` is a name, restricted to
/// lowercase: host names compare without case, and a name's bytes are key material. systemd's
/// `hostname_is_valid` and NixOS's `networking.hostName` accept every `Name`.
///
/// Deserializing parses.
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
    /// [`Error::Value`] if the text is not a name.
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
    /// [`Error::Value`] if the text is not a name.
    fn try_from(text: String) -> Result<Self> {
        let alphanumeric = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
        let label = text.len() <= MAX_LEN
            && text.starts_with(alphanumeric)
            && text.ends_with(alphanumeric)
            && text
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if label {
            Ok(Name(text))
        } else {
            Err(Error::Value {
                expected: NAME,
                found: text,
                source: None,
            })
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

/// A user a host declares, from `users/`.
///
/// The grammar is POSIX's portable user name, `[a-z_][a-z0-9_-]*`, at most 32 characters, except
/// `root`, whose files are managed by absolute path.
///
/// # Examples
///
/// ```
/// use identity::UserName;
///
/// let user: UserName = "dyl".parse()?;
/// assert_eq!(user.as_str(), "dyl");
/// assert!("root".parse::<UserName>().is_err());
/// # Ok::<(), identity::Error>(())
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct UserName(String);

impl UserName {
    /// Returns the name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for UserName {
    type Err = Error;

    /// Parses a user name.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] if the text is not a user name.
    fn from_str(text: &str) -> Result<Self> {
        UserName::try_from(text.to_owned())
    }
}

impl TryFrom<String> for UserName {
    type Error = Error;

    /// Parses a user name, keeping the text it parsed.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] if the text is not a user name.
    fn try_from(text: String) -> Result<Self> {
        let portable = text.len() <= USER_NAME_MAX
            && text.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
            && text
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
        if portable && text != ROOT {
            Ok(UserName(text))
        } else {
            Err(Error::Value {
                expected: USER_NAME,
                found: text,
                source: None,
            })
        }
    }
}

impl From<UserName> for String {
    fn from(user: UserName) -> Self {
        user.0
    }
}

impl fmt::Display for UserName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use proptest::sample::Index;

    use super::*;
    use crate::fixture::LABEL;

    // Labels that break the grammar in one place: empty, a leading dash, a trailing dash, a
    // character outside the alphabet, or a length past `MAX_LEN`.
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

    // A label may begin with a digit (RFC 1123); a dash at either end, a dot, an uppercase letter
    // and an underscore are refused.
    #[test]
    fn label_may_begin_with_a_digit() {
        for text in ["012", "0", "3-dev", "9a", "dev-3"] {
            assert_eq!(text.parse::<Name>().expect(text).as_str(), text);
        }
        for text in ["-12", "12-", "0.1", "0A", "0_1", ""] {
            let parsed = text.parse::<Name>();
            assert!(matches!(parsed, Err(Error::Value { .. })), "{text:?}");
        }
    }

    // Each refusal states the length its type allows.
    #[test]
    fn refusal_states_the_limit() {
        assert!(NAME.contains(&format!("at most {MAX_LEN} characters")));
        assert!(USER_NAME.contains(&format!("at most {USER_NAME_MAX} characters")));
    }

    #[test]
    fn user_name_is_portable_and_other_than_root() {
        for name in ["dyl", "_build", "a-b_c9"] {
            assert!(name.parse::<UserName>().is_ok(), "{name}");
        }
        for name in [
            "",
            "root",
            "9dyl",
            "-dyl",
            "Dyl",
            "dyl.bak",
            &"a".repeat(33),
        ] {
            let refusal = name.parse::<UserName>().expect_err(name);
            assert!(matches!(refusal, Error::Value { .. }), "{name}: {refusal}");
        }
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
            prop_assert!(matches!(parsed, Err(Error::Value { .. })), "{text:?} parsed as {parsed:?}");
        }

        #[test]
        fn name_decodes_as_it_encodes(text in LABEL) {
            let name: Name = text.parse().expect("a DNS label");
            let bytes = postcard::to_allocvec(&name).expect("a name encodes");
            let decoded: Name = postcard::from_bytes(&bytes).expect("a name");
            prop_assert_eq!(decoded, name);
        }

        // Each validated name parses alike through `FromStr` and `TryFrom<String>`.
        #[test]
        fn parse_and_try_from_agree(text in "[a-z_A-Z0-9-]{0,40}") {
            prop_assert_eq!(
                text.parse::<Name>().ok(),
                Name::try_from(text.clone()).ok()
            );
            prop_assert_eq!(
                text.parse::<UserName>().ok(),
                UserName::try_from(text.clone()).ok()
            );
        }

        // Deserializing parses: the encoding of an invalid label fails to decode as a name.
        #[test]
        fn invalid_label_fails_to_decode(text in invalid()) {
            let bytes = postcard::to_allocvec(&text).expect("a string encodes");
            prop_assert!(postcard::from_bytes::<Name>(&bytes).is_err());
        }
    }
}
